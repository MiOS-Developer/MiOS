// AI-hint: Per-request values that follow a request into the tasks it starts, with the copy-on-spawn rule of Python's contextvars.
// AI-related: src/mios-rs/mios-agent-pipe/src/app.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
//! Each variable is its own type: `#[derive(Clone)] struct Depth(u32);`, then `ctx::set(Depth(1))`, `ctx::get::<Depth>()`.
use futures_util::{
    future::{select_all, BoxFuture, Shared, WeakShared},
    StreamExt,
};
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::HashMap,
    future::Future,
    pin::{pin, Pin},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

type Vars = HashMap<TypeId, Arc<dyn Any + Send + Sync>>;

tokio::task_local! {
    static VARS: RefCell<Vars>;
}

fn snapshot() -> Vars {
    VARS.try_with(|vars| vars.borrow().clone())
        .unwrap_or_default()
}

/// The value set in this context, or None (use `unwrap_or` for the variable's default).
pub fn get<T: Clone + Send + Sync + 'static>() -> Option<T> {
    VARS.try_with(|vars| {
        vars.borrow()
            .get(&TypeId::of::<T>())
            .and_then(|held| held.downcast_ref::<T>())
            .cloned()
    })
    .ok()
    .flatten()
}

/// Set a value for the rest of this context. Outside any context it does nothing.
/// Returns what was there, for `reset`.
pub fn set<T: Clone + Send + Sync + 'static>(value: T) -> Option<T> {
    let old = get::<T>();
    let _ = VARS.try_with(|vars| vars.borrow_mut().insert(TypeId::of::<T>(), Arc::new(value)));
    old
}

/// Put back what `set` returned.
pub fn reset<T: Clone + Send + Sync + 'static>(old: Option<T>) {
    let _ = VARS.try_with(|vars| match old {
        Some(value) => {
            vars.borrow_mut().insert(TypeId::of::<T>(), Arc::new(value));
        }
        None => {
            vars.borrow_mut().remove(&TypeId::of::<T>());
        }
    });
}

/// Run `work` in a copy of the current context: its `set` calls are not seen outside.
/// The server wraps every request in this; `asyncio.create_task` and `gather` children need it too.
pub fn scope<F: Future>(work: F) -> impl Future<Output = F::Output> {
    VARS.scope(RefCell::new(snapshot()), work)
}

/// `asyncio.create_task`: a background task in a copy of the current context.
pub fn spawn<F>(work: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    tokio::spawn(scope(work))
}

/// A task that is cancelled when this handle is dropped, for work that must not outlive its owner.
pub struct Owned<T>(tokio::task::JoinHandle<T>, Option<Arc<dyn GiveUp>>);

pub fn spawn_owned<F>(work: F) -> Owned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Owned(spawn(work), None)
}

/// `spawn_owned` that runs `work` up to its first wait before it returns. Tasks started one after the other then
/// queue for a limited resource in that order, as they do on Python's one event loop.
pub fn spawn_in_order<F>(work: F) -> Owned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let mut work = Box::pin(scope(work));
    // The task polls again at once and leaves its own waker, so this one is never needed.
    // Outside the caller's step budget: when that is spent, a free resource would answer "wait" and the order be lost.
    let first = pin!(tokio::task::unconstrained(work.as_mut()))
        .poll(&mut Context::from_waker(Waker::noop()));
    if let Poll::Ready(done) = first {
        return Owned(tokio::spawn(std::future::ready(done)), None);
    }
    let shared = Arc::new(Held(Mutex::new(Some(work))));
    let task = shared.clone();
    let task = std::future::poll_fn(move |cx| {
        let mut held = task.lock();
        let Some(work) = held.as_mut() else {
            return Poll::Pending; // given up; the abort ends the task
        };
        let step = work.as_mut().poll(cx);
        if step.is_ready() {
            *held = None;
        }
        step
    });
    Owned(tokio::spawn(task), Some(shared))
}

/// Work that another thread may be running at the moment it is given up: `abort` would let that step go on, and it
/// could still get what a task before it gives back.
struct Held<F>(Mutex<Option<Pin<Box<F>>>>);

impl<F> Held<F> {
    fn lock(&self) -> MutexGuard<'_, Option<Pin<Box<F>>>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

trait GiveUp: Send + Sync {
    /// Waits for the step that is running, if any; afterwards the work is gone and nothing of it runs again.
    fn give_up(&self);
}

impl<F: Send> GiveUp for Held<F> {
    fn give_up(&self) {
        let work = self.lock().take();
        drop(work);
    }
}

/// Holders of tasks that were started in this order. Dropping it cancels the last one first, so that a task that still
/// queues for something does not get it from one that is cancelled.
pub struct LastFirst<T>(pub Vec<T>);

impl<T> Drop for LastFirst<T> {
    fn drop(&mut self) {
        while self.0.pop().is_some() {}
    }
}

impl<T> std::ops::Deref for LastFirst<T> {
    type Target = Vec<T>;
    fn deref(&self) -> &Vec<T> {
        &self.0
    }
}

impl<T> std::ops::DerefMut for LastFirst<T> {
    fn deref_mut(&mut self) -> &mut Vec<T> {
        &mut self.0
    }
}

impl<T> Owned<T> {
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
    pub fn cancel(&self) {
        self.0.abort();
        if let Some(work) = &self.1 {
            work.give_up();
        }
    }
}

impl<T> Future for Owned<T> {
    type Output = Result<T, tokio::task::JoinError>;
    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// How much of a request's current work is given up when its client leaves; the server sets it for each request.
#[derive(Clone)]
pub struct Abandon(tokio::sync::watch::Sender<usize>);

impl Abandon {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Abandon {
        Abandon(tokio::sync::watch::Sender::new(0))
    }

    /// Ends once the request is in work that is given up.
    pub async fn wanted(&self) {
        let _ = self.0.subscribe().wait_for(|works| *works > 0).await;
    }
}

/// While this is held, a client that leaves ends the whole request; without it the request goes on to its end.
#[must_use = "the request is only given up while this is held"]
pub struct EndsWithClient(Option<Abandon>);

pub fn ends_with_client() -> EndsWithClient {
    let abandon = get::<Abandon>();
    if let Some(Abandon(works)) = &abandon {
        works.send_modify(|works| *works += 1);
    }
    EndsWithClient(abandon)
}

impl Drop for EndsWithClient {
    fn drop(&mut self) {
        if let Some(Abandon(works)) = &self.0 {
            works.send_modify(|works| *works -= 1);
        }
    }
}

/// Resolves once a request has lost its permission.
pub type Lost = Shared<BoxFuture<'static, ()>>;

/// The permissions this request is held to. Weak, so that a background task it leaves behind does not keep asking.
#[derive(Clone, Default)]
struct HeldTo(Vec<WeakShared<BoxFuture<'static, ()>>>);

/// Everything `spawn_held` starts in this context ends with `lost`, on top of what already ends it.
pub fn hold_to(lost: &Lost) {
    let mut held = get::<HeldTo>().unwrap_or_default();
    held.0.extend(lost.downgrade());
    set(held);
}

/// Work that a caller who hangs up must not stop, but the loss of the caller's permission does: then it is None.
/// A plain `spawn` would go on with the rights of someone who no longer has them.
pub fn spawn_held<F>(work: F) -> tokio::task::JoinHandle<Option<F::Output>>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    let held = get::<HeldTo>().unwrap_or_default().0;
    let held: Vec<Lost> = held.iter().filter_map(WeakShared::upgrade).collect();
    spawn(async move {
        if held.is_empty() {
            return Some(work.await);
        }
        tokio::select! {
            biased;
            _ = select_all(held) => None,
            done = work => Some(done),
        }
    })
}

pub type TextStream = Pin<Box<dyn futures_util::Stream<Item = String> + Send>>;

/// Where a producer hands over its next piece of text.
#[derive(Clone)]
pub struct Yield(tokio::sync::mpsc::Sender<String>);

impl Yield {
    /// `yield text`: waits until the reader has room. When the reader is gone the producer is
    /// cancelled here, as closing an async generator does.
    pub async fn send(&self, text: impl Into<String>) {
        if self.0.send(text.into()).await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// An async generator of text: `stream(|out| async move { out.send("a").await; })`.
/// The producer runs in a copy of the current context and stops when the stream is dropped.
pub fn stream<F, W>(produce: F) -> TextStream
where
    F: FnOnce(Yield) -> W,
    W: Future<Output = ()> + Send + 'static,
{
    let (send, receive) = tokio::sync::mpsc::channel(1);
    let task = spawn_owned(produce(Yield(send)));
    Box::pin(futures_util::stream::unfold(
        (receive, Some(task)),
        |(mut receive, mut task)| async move {
            match receive.recv().await {
                Some(text) => Some((text, (receive, task))),
                None => {
                    // A producer that panicked must break the stream, not end it as if complete.
                    if let Some(Err(why)) = match task.take() {
                        Some(task) => Some(task.await),
                        None => None,
                    } {
                        if why.is_panic() {
                            std::panic::resume_unwind(why.into_panic());
                        }
                    }
                    None
                }
            }
        },
    ))
}

/// `stream` for a producer that can fail: its error is the last item.
pub fn try_stream<F, W>(
    produce: F,
) -> futures_util::stream::BoxStream<'static, Result<String, String>>
where
    F: FnOnce(Yield) -> W,
    W: Future<Output = Result<(), String>> + Send + 'static,
{
    let (failed, failure) = tokio::sync::oneshot::channel();
    let texts = stream(|out| {
        let work = produce(out);
        async move {
            if let Err(why) = work.await {
                let _ = failed.send(why);
            }
        }
    });
    let end = futures_util::stream::once(failure).filter_map(|end| async { end.ok().map(Err) });
    texts.map(Ok).chain(end).boxed()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, PartialEq)]
    struct Hop(u8);

    #[tokio::test]
    async fn a_producers_error_ends_the_stream() {
        for (end, more) in [
            (Ok(()), None),
            (Err("no".to_owned()), Some(Err("no".into()))),
        ] {
            let sent = try_stream(|out| async move {
                out.send("a").await;
                end
            });
            let items: Vec<_> = sent.collect().await;
            assert_eq!(
                items,
                [vec![Ok("a".to_owned())], Vec::from_iter(more)].concat()
            );
        }
    }

    #[tokio::test]
    async fn children_copy_and_do_not_leak_back() {
        scope(async {
            set(Hop(1));
            let child = spawn(async {
                let seen = get::<Hop>();
                set(Hop(9));
                seen
            });
            assert_eq!(child.await.unwrap(), Some(Hop(1)));
            assert_eq!(get::<Hop>(), Some(Hop(1)));
            let old = set(Hop(2));
            reset(old);
            assert_eq!(get::<Hop>(), Some(Hop(1)));
        })
        .await;
        assert_eq!(get::<Hop>(), None);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn tasks_started_in_order_queue_in_order() {
        for _ in 0..50 {
            let gate = Arc::new(tokio::sync::Semaphore::new(1));
            let held = gate.clone().acquire_owned().await.unwrap();
            let served = Arc::new(std::sync::Mutex::new(Vec::new()));
            let tasks: Vec<_> = (0..8)
                .map(|n| {
                    let (gate, served) = (gate.clone(), served.clone());
                    spawn_in_order(async move {
                        let _turn = gate.acquire().await.unwrap();
                        served.lock().unwrap().push(n);
                    })
                })
                .collect();
            drop(held);
            for task in tasks {
                task.await.unwrap();
            }
            assert_eq!(*served.lock().unwrap(), (0..8).collect::<Vec<_>>());
        }
        assert_eq!(spawn_in_order(async { 7 }).await.unwrap(), 7);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_waiting_task_gets_nothing_from_one_that_is_dropped_with_it() {
        let ran = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        for _ in 0..200 {
            let gate = Arc::new(tokio::sync::Semaphore::new(1));
            let tasks = (0..3).map(|_| {
                let (gate, ran) = (gate.clone(), ran.clone());
                spawn_in_order(async move {
                    let _turn = gate.acquire().await.unwrap();
                    ran.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    std::future::pending::<()>().await;
                })
            });
            drop(LastFirst(tasks.collect()));
            drop(gate.acquire().await.unwrap());
        }
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 200);

        // Also one that another thread runs at that moment, just before it asks for its turn.
        let gate = Arc::new(tokio::sync::Semaphore::new(1));
        let (entered, running) = tokio::sync::oneshot::channel();
        let (first, second, got) = (gate.clone(), gate.clone(), ran.clone());
        let tasks = vec![
            spawn_in_order(async move {
                let _turn = first.acquire().await.unwrap();
                std::future::pending::<()>().await;
            }),
            spawn_in_order(async move {
                tokio::task::yield_now().await;
                entered.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(50));
                let _turn = second.acquire().await.unwrap();
                got.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            }),
        ];
        running.await.unwrap();
        drop(LastFirst(tasks));
        drop(gate.acquire().await.unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert_eq!(ran.load(std::sync::atomic::Ordering::SeqCst), 200);
    }

    #[tokio::test]
    #[allow(clippy::async_yields_async)] // the task is what the request leaves behind
    async fn held_work_outlives_its_caller_but_not_the_permission() {
        use futures_util::FutureExt;
        // Work that begins, waits for `go`, and only then acts. Its request holds two permissions.
        let request = |lost: [tokio::sync::oneshot::Receiver<()>; 2]| {
            let (go, wait) = tokio::sync::oneshot::channel::<()>();
            let acted = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let act = acted.clone();
            let task = scope(async move {
                let lost = lost.map(|lost| lost.map(|_| ()).boxed().shared());
                lost.iter().for_each(hold_to);
                // The request ends here, and with it the only other holders of `lost`.
                spawn_held(async move {
                    let _ = wait.await;
                    act.store(true, std::sync::atomic::Ordering::SeqCst);
                })
            });
            (task, go, acted)
        };
        let acted = |flag: &Arc<std::sync::atomic::AtomicBool>| {
            flag.load(std::sync::atomic::Ordering::SeqCst)
        };
        for which in [0, 1] {
            let (mut ends, lost) = {
                let ((a, x), (b, y)) = (
                    tokio::sync::oneshot::channel(),
                    tokio::sync::oneshot::channel(),
                );
                (vec![a, b], [x, y])
            };
            let (task, go, flag) = request(lost);
            let task = task.await;
            tokio::task::yield_now().await;
            ends.remove(which).send(()).unwrap();
            drop(go); // the work could go on now
            assert_eq!(task.await.unwrap(), None);
            assert!(!acted(&flag), "nothing runs after the permission is gone");
        }
        let ((_a, x), (_b, y)) = (
            tokio::sync::oneshot::channel(),
            tokio::sync::oneshot::channel(),
        );
        let (task, go, flag) = request([x, y]);
        let task = task.await;
        go.send(()).unwrap();
        assert_eq!(task.await.unwrap(), Some(()));
        assert!(acted(&flag));
        assert_eq!(spawn_held(async { 1 }).await.unwrap(), Some(1));
    }

    #[tokio::test]
    async fn a_dropped_stream_stops_its_producer() {
        struct Flag(Arc<std::sync::atomic::AtomicBool>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, std::sync::atomic::Ordering::SeqCst);
            }
        }
        let stopped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = Flag(stopped.clone());
        let mut texts = stream(|out| async move {
            let _flag = flag;
            for n in 0..u32::MAX {
                out.send(n.to_string()).await;
            }
        });
        assert_eq!(texts.next().await.as_deref(), Some("0"));
        assert_eq!(texts.next().await.as_deref(), Some("1"));
        drop(texts);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while !stopped.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        let whole: Vec<_> = stream(|out| async move { out.send("x").await })
            .collect()
            .await;
        assert_eq!(whole, ["x"]);
    }
}
