// AI-hint: Compares the embeddings of a council's answers before they are merged: near-duplicates are dropped, and when all agree one answer is shipped without the aggregator model.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/council_diversity.py, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs, src/mios-rs/mios-agent-pipe/src/kernel/clusterhealth.rs
use crate::{
    app::{App, Part},
    kernel::config::Config,
    py,
    routing::toolsearch::cosine,
    server::enrich::{embed_one, SEARCH_QUERY},
};
use futures_util::future::{join_all, BoxFuture};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc,
};

/// How many aggregations came up and how many of them were bypassed.
#[derive(Default)]
pub struct CouncilStats {
    total: AtomicU64,
    bypassed: AtomicU64,
}

impl Part for CouncilStats {
    fn build(_: &App) -> Self {
        Self::default()
    }
}

/// Record one aggregation opportunity.
pub fn note_aggregator(app: &Arc<App>, bypassed: bool) {
    let stats = app.part::<CouncilStats>();
    stats.total.fetch_add(1, Ordering::Relaxed);
    if bypassed {
        stats.bypassed.fetch_add(1, Ordering::Relaxed);
    }
}

/// The percentage of aggregations bypassed so far, to two decimals.
pub fn bypassed_pct(app: &Arc<App>) -> f64 {
    let stats = app.part::<CouncilStats>();
    let total = stats.total.load(Ordering::Relaxed);
    if total == 0 {
        return 0.0;
    }
    let share = 100.0 * stats.bypassed.load(Ordering::Relaxed) as f64 / total as f64;
    // Formatting rounds the exact binary value, as Python's round() does.
    format!("{share:.2}").parse().unwrap_or(share)
}

/// The council agreed, so `node`, its most central answer, stands for all of it.
#[derive(Clone, Debug)]
pub struct Bypass {
    pub node: Value,
    pub mean_similarity: f64,
    pub council_size: usize,
}

/// The similarity of every pair of answers, 1.0 on the diagonal.
struct Similarity(Vec<Vec<f64>>);

impl Similarity {
    fn of(vectors: &[Vec<f64>], compare: impl Fn(&[f64], &[f64]) -> f64) -> Similarity {
        let mut rows = vec![vec![1.0; vectors.len()]; vectors.len()];
        for i in 0..vectors.len() {
            for j in i + 1..vectors.len() {
                rows[i][j] = compare(&vectors[i], &vectors[j]);
                rows[j][i] = rows[i][j];
            }
        }
        Similarity(rows)
    }

    /// An answer's mean similarity to the others.
    fn mean(&self, i: usize) -> f64 {
        let others = self.0[i].iter().enumerate().filter(|(j, _)| *j != i);
        sum(others.map(|(_, s)| *s)) / (self.0.len() - 1) as f64
    }

    /// The mean over all pairs when every pair is more alike than `threshold`.
    fn agreement(&self, threshold: f64) -> Option<f64> {
        let rows = self.0.iter().enumerate();
        let pairs: Vec<f64> = rows.flat_map(|(i, row)| row[i + 1..].to_vec()).collect();
        let agreed = !pairs.is_empty() && pairs.iter().all(|s| *s > threshold);
        agreed.then(|| sum(pairs.iter().copied()) / pairs.len() as f64)
    }

    /// The answer closest to all the others; the first of equals.
    fn medoid(&self) -> usize {
        lowest(0..self.0.len(), |i| -self.mean(i)).map_or(0, |(i, _)| i)
    }

    /// The answers that are not near-duplicates: the one least like the rest, then always the one least
    /// like those already chosen, until that one is over `threshold`.
    fn diverse(&self, threshold: f64) -> Vec<usize> {
        let mut left: Vec<usize> = (0..self.0.len()).collect();
        let mut chosen = Vec::new();
        let mut next = lowest(left.iter().copied(), |i| self.mean(i));
        while let Some((i, _)) = next {
            chosen.push(i);
            left.retain(|j| *j != i);
            next = lowest(left.iter().copied(), |i| {
                let to_chosen = chosen.iter().map(|q| self.0[i][*q]);
                to_chosen.fold(f64::NEG_INFINITY, f64::max)
            })
            .filter(|(_, nearest)| *nearest <= threshold);
        }
        chosen
    }
}

/// Python's `sum()` of floats, which carries the rounding error along: equal answers list the same similarities
/// in different orders and must still get equal means.
fn sum(values: impl Iterator<Item = f64>) -> f64 {
    let (total, lost) = values.fold((0.0_f64, 0.0), |(total, lost), value| {
        let next = total + value;
        let (large, small) = if total.abs() >= value.abs() {
            (total, value)
        } else {
            (value, total)
        };
        (next, lost + ((large - next) + small))
    });
    total + lost
}

/// The first item with the lowest score, and that score.
fn lowest(
    items: impl Iterator<Item = usize>,
    score: impl Fn(usize) -> f64,
) -> Option<(usize, f64)> {
    items
        .map(|i| (i, score(i)))
        .reduce(|best, next| if next.1 < best.1 { next } else { best })
}

/// The configured gates over the nodes of one council.
fn gate(
    config: &Config,
    mut nodes: Vec<Value>,
    alike: &Similarity,
) -> (Vec<Value>, Option<Bypass>) {
    if config.council_aggregator_bypass {
        if let Some(mean_similarity) = alike.agreement(config.council_aggregator_bypass_threshold) {
            let bypass = Bypass {
                node: nodes[alike.medoid()].clone(),
                mean_similarity,
                council_size: nodes.len(),
            };
            return (nodes, Some(bypass));
        }
    }
    if config.council_diversity_gate {
        let keep = alike.diverse(config.council_diversity_threshold);
        let mut at = 0..;
        nodes.retain(|_| at.next().is_some_and(|i| keep.contains(&i)));
    }
    (nodes, None)
}

/// The nodes to merge, by their `output`, and the bypass if the council agreed (then the nodes are unchanged).
/// The configuration says which gates are on; with none on, or when embedding fails, the nodes come back as given.
/// The caller records the `aggregator_bypass` event.
pub fn apply_council_gates<'a>(
    app: &'a Arc<App>,
    nodes: Vec<Value>,
) -> BoxFuture<'a, (Vec<Value>, Option<Bypass>)> {
    Box::pin(async move {
        let config = app.part::<Config>();
        if !(config.council_diversity_gate || config.council_aggregator_bypass) || nodes.len() < 2 {
            return (nodes, None);
        }
        let texts: Vec<String> = nodes
            .iter()
            .map(|node| py::str_or_empty(&node["output"]))
            .collect();
        let embeddings = texts
            .iter()
            .map(|text| embed_one(app, text, Some(SEARCH_QUERY), "apply_council_gates", false));
        let vectors: Option<Vec<Vec<f64>>> = join_all(embeddings)
            .await
            .into_iter()
            .map(|vector| vector.filter(|v| !v.is_empty()))
            .collect();
        match vectors {
            Some(vectors) => gate(&config, nodes, &Similarity::of(&vectors, cosine)),
            None => (nodes, None),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Json, Router};
    use rand::{rngs::StdRng, Rng, SeedableRng};
    use serde_json::json;

    /// Of length one, near enough. "MISS" has no embedding.
    fn vector(name: &str) -> Vec<f64> {
        match name {
            "A" => vec![1.0, 0.0, 0.0],
            "B" => vec![0.0, 1.0, 0.0],
            "C" => vec![0.0, 0.0, 1.0],
            "An" => vec![0.9999, 0.01414, 0.0],
            "Am" => vec![0.8, 0.6, 0.0],
            "Left" => vec![0.995, -0.0998, 0.0],
            "Right" => vec![0.995, 0.0998, 0.0],
            _ => vec![],
        }
    }

    /// Every chosen answer exists, once, and none is over `threshold` alike to another; a council keeps someone.
    fn is_diverse(alike: &Similarity, threshold: f64, chosen: &[usize]) -> bool {
        let of = |i: usize| chosen.iter().filter(move |j| **j != i);
        chosen.is_empty() == alike.0.is_empty()
            && chosen.iter().all(|i| {
                *i < alike.0.len()
                    && of(*i).count() == chosen.len() - 1
                    && of(*i).all(|j| alike.0[*i][*j] <= threshold + 1e-12)
            })
    }

    #[test]
    fn choices_and_shares_match_the_python() {
        for (names, diverse, agreed, medoid) in [
            ("", vec![], None, 0),
            ("A", vec![0], None, 0),
            ("A A", vec![0], Some(1.0), 0),
            ("A B", vec![0, 1], None, 0),
            ("A An", vec![0], Some(0.9999), 0),
            ("A A B", vec![2, 0], None, 0),
            ("A An Am", vec![2, 0], None, 1),
            ("Am A An B", vec![3, 1, 0], None, 0),
            ("A B C", vec![0, 1, 2], None, 0),
            ("A A A", vec![0], Some(1.0), 0),
        ] {
            let vectors: Vec<_> = names.split_whitespace().map(vector).collect();
            let alike = Similarity::of(&vectors, |a, b| a.iter().zip(b).map(|(x, y)| x * y).sum());
            assert_eq!(alike.diverse(0.92), diverse, "{names}");
            assert_eq!(alike.agreement(0.95), agreed, "{names}");
            assert_eq!(alike.medoid(), medoid, "{names}");
        }

        let mut rng = StdRng::seed_from_u64(1767);
        for _ in 0..300 {
            let (size, of) = (rng.gen_range(2..=6), rng.gen_range(0..=8));
            let threshold = rng.gen_range(-0.5..1.0);
            let mut one = || (0..size).map(|_| rng.gen_range(-1.0..1.0)).collect();
            let vectors: Vec<Vec<f64>> = (0..of).map(|_| one()).collect();
            let alike = Similarity::of(&vectors, cosine);
            let chosen = alike.diverse(threshold);
            assert!(
                is_diverse(&alike, threshold, &chosen),
                "{vectors:?} {threshold} {chosen:?}"
            );
        }
        // The check itself refuses near-duplicates, a repeated answer and an empty choice.
        let twins = Similarity::of(&[vector("A"), vector("A")], cosine);
        for chosen in [&[0, 1][..], &[0, 0], &[]] {
            assert!(!is_diverse(&twins, 0.5, chosen), "{chosen:?}");
        }

        // Equal answers list their similarities in different orders and get equal means.
        let row = [1.0, 0.1, 0.2, 0.3, 0.7];
        for order in [[0, 1, 2, 3, 4], [0, 1, 3, 4, 2], [1, 2, 3, 4, 0]] {
            assert_eq!(sum(order.into_iter().map(|i| row[i])), 2.3, "{order:?}");
        }

        for (bypassed, total, expected) in [
            (0, 0, 0.0),
            (2, 4, 50.0),
            (1, 3, 33.33),
            (1, 32, 3.12),
            (3, 32, 9.38),
            (7, 9, 77.78),
        ] {
            let app = App::for_test("", &[]);
            (0..total).for_each(|i| note_aggregator(&app, i < bypassed));
            assert_eq!(bypassed_pct(&app), expected, "{bypassed} of {total}");
        }
    }

    #[tokio::test]
    async fn agreement_ships_one_answer_and_otherwise_duplicates_are_dropped() {
        let asked = Arc::new(AtomicU64::new(0));
        let count = asked.clone();
        let embed = move |Json(body): Json<Value>| async move {
            count.fetch_add(1, Ordering::Relaxed);
            let text = body["input"].as_str().unwrap_or_default();
            let vector = vector(text.trim_start_matches(SEARCH_QUERY));
            Json(json!({"data": [{"embedding": vector}]}))
        };
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/embed", listener.local_addr().unwrap());
        let router = Router::new().route("/embed", post(embed));
        tokio::spawn(async move { axum::serve(listener, router).await });

        let diverse = "diversity_gate = true\n";
        let bypass = "aggregator_bypass = true\n";
        let both = &format!("{diverse}{bypass}");
        for (gates, names, kept, agreed, embedded) in [
            ("", "A A", "A A", None, 0),
            (diverse, "A", "A", None, 0),
            (both, "A", "A", None, 0),
            (both, "", "", None, 0),
            (diverse, "A A", "A", None, 2),
            (diverse, "A B", "A B", None, 2),
            // The survivors keep their own order, not the order they were chosen in.
            (both, "Am A An B", "Am A B", None, 4),
            (bypass, "A A A", "A A A", Some(("A", 1.0)), 3),
            (both, "A A A", "A A A", Some(("A", 1.0)), 3),
            // The answer that ships is the one closest to the others, not the first.
            (
                both,
                "Left A Right",
                "Left A Right",
                Some(("A", 0.990_031_5)),
                3,
            ),
            (bypass, "A B C", "A B C", None, 3),
            (bypass, "A A B", "A A B", None, 3),
            // Without every embedding nothing is judged.
            (both, "A A MISS", "A A MISS", None, 3),
        ] {
            let nodes = |names: &str| -> Vec<Value> {
                let names = names.split_whitespace();
                names.map(|n| json!({"output": n, "tag": n})).collect()
            };
            let app = App::for_test(
                &format!("[council]\n{gates}"),
                &[("MIOS_VERB_EMBED_URL", &url)],
            );
            asked.store(0, Ordering::Relaxed);
            let (left, found) = apply_council_gates(&app, nodes(names)).await;
            let label = format!("{gates}{names}");
            assert_eq!(left, nodes(kept), "{label}");
            assert_eq!(asked.load(Ordering::Relaxed), embedded, "{label}");
            assert_eq!(found.is_some(), agreed.is_some(), "{label}");
            if let (Some(found), Some((node, mean))) = (found, agreed) {
                assert_eq!(
                    (found.node, found.council_size),
                    (nodes(node).remove(0), 3),
                    "{label}"
                );
                assert!(
                    (found.mean_similarity - mean).abs() < 1e-7,
                    "{label}: {}",
                    found.mean_similarity
                );
            }
        }
    }
}
