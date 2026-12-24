// AI-hint: Per-request values that follow a request into the tasks it starts, with the copy-on-spawn rule of Python's contextvars.
// AI-related: src/mios-rs/mios-agent-pipe/src/app.rs, usr/lib/mios/agent-pipe/mios_pipe/routing/chat.py
//! Each variable is its own type: `#[derive(Clone)] struct Depth(u32);`, then `ctx::set(Depth(1))`, `ctx::get::<Depth>()`.
use std::{
    any::{Any, TypeId},
    cell::RefCell,
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::Arc,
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
pub struct Owned<T>(tokio::task::JoinHandle<T>);

pub fn spawn_owned<F>(work: F) -> Owned<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    Owned(spawn(work))
}

impl<T> Owned<T> {
    pub fn is_finished(&self) -> bool {
        self.0.is_finished()
    }
    pub fn cancel(&self) {
        self.0.abort();
    }
}

impl<T> Future for Owned<T> {
    type Output = Result<T, tokio::task::JoinError>;
    fn poll(
        mut self: Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Self::Output> {
        Pin::new(&mut self.0).poll(cx)
    }
}

impl<T> Drop for Owned<T> {
    fn drop(&mut self) {
        self.0.abort();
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

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::StreamExt;

    #[derive(Clone, Debug, PartialEq)]
    struct Hop(u8);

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
