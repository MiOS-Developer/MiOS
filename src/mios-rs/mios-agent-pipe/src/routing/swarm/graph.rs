// AI-hint: Turns the tasks a request splits into into a graph with one agent for each, and moves nodes away from agents that are down.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/routing/swarm.py, src/mios-rs/mios-agent-pipe/src/routing/swarm.rs, src/mios-rs/mios-agent-pipe/src/routing/agentreg.rs
use super::{either, text};
use crate::{
    app::App,
    py,
    routing::{
        agentreg::{dedup_pool_by_target, AgentRegistry, Registry},
        turn::pick_agent,
    },
    server::{registries::is_slow_lane_ep, settings::Settings},
};
use serde_json::{json, Value};
use std::{collections::HashSet, sync::Arc};

/// What the assignment of agents needs to know about them.
struct Fleet<'a> {
    registry: &'a Registry,
    pick: &'a dyn Fn(&str) -> String,
    dedup: &'a dyn Fn(&[String]) -> Vec<String>,
    slow: &'a dyn Fn(&str) -> bool,
}

impl Fleet<'_> {
    fn eligible(&self, name: &str, include_research: bool) -> bool {
        let row = self.registry.get(name).unwrap_or(&Value::Null);
        let fanout = row.get("fanout").map(py::str).unwrap_or_default();
        !matches!(fanout.trim().to_lowercase().as_str(), "false" | "no" | "0")
            && (include_research || !py::truthy(&row["research_only"]))
    }

    fn is_slow(&self, name: &str) -> bool {
        let row = self.registry.get(name).unwrap_or(&Value::Null);
        (self.slow)(&py::str_or_empty(&row["endpoint"]))
    }

    /// The agents that may take a task, in registry order.
    fn pool(&self, live: Option<&HashSet<String>>, include_research: bool) -> Vec<String> {
        let all: Vec<String> = self
            .registry
            .keys()
            .filter(|name| self.eligible(name, include_research))
            .cloned()
            .collect();
        let up: Vec<String> = all
            .iter()
            .filter(|name| live.is_none_or(|live| live.contains(*name)))
            .cloned()
            .collect();
        (self.dedup)(if up.is_empty() { &all } else { &up })
    }

    fn assign(&self, wanted: &str, pool: &[String], used: &[String], research: bool) -> String {
        let unused = || pool.iter().find(|name| !used.contains(name)).cloned();
        let mut name = if self.registry.contains_key(wanted) {
            wanted.to_owned()
        } else if wanted.is_empty() {
            String::new()
        } else {
            (self.pick)(wanted)
        };
        if !name.is_empty() && !pool.contains(&name) && !self.eligible(&name, research) {
            name = unused().or_else(|| pool.first().cloned()).unwrap_or(name);
        }
        if name.is_empty() || (used.contains(&name) && used.len() < pool.len()) {
            name = unused().unwrap_or(name);
        }
        if name.is_empty() {
            name = (self.pick)("");
        }
        name
    }
}

fn flag(value: &Value) -> bool {
    match value {
        Value::Bool(on) => *on,
        Value::String(text) => {
            matches!(text.trim().to_lowercase().as_str(), "true" | "1" | "yes")
        }
        _ => false,
    }
}

fn build_dag(
    fleet: &Fleet,
    settings: &Settings,
    tasks: &[Value],
    live: Option<&HashSet<String>>,
    research: bool,
) -> Value {
    let mut seen = HashSet::new();
    let mut unique: Vec<&Value> = tasks
        .iter()
        .filter(|task| {
            let key = either(task, "refined_text", "title").to_lowercase();
            task.is_object() && (key.is_empty() || seen.insert(py::head(&key, 80).to_owned()))
        })
        .collect();
    if let Ok(width @ 1..) = usize::try_from(settings.swarm_max_width) {
        unique.truncate(width);
    }
    let pool = fleet.pool(live, research);
    let mut used: Vec<String> = Vec::new();
    let mut nodes: Vec<Value> = Vec::new();
    for (n, task) in (1..).zip(&unique) {
        let mut prompt = either(task, "refined_text", "title");
        if prompt.is_empty() {
            continue;
        }
        let local = flag(&task["local_state"]);
        let web = flag(&task["web"]) || flag(&task["news"]);
        if local {
            prompt = format!(
                "Use your LOCAL system tools (system_status, mios_apps, process_list, system_logs as needed) to \
                 read THIS computer's REAL current state -- never guess or web-search. Task: {prompt}"
            );
        } else if web {
            prompt = format!(
                "Use your WEB tools (web_search / web_extract) to fetch CURRENT external information -- never \
                 answer from memory. Task: {prompt}"
            );
        }
        let agent = fleet.assign(&text(task, "target_agent"), &pool, &used, research);
        let title = match &task["title"] {
            title if py::truthy(title) => py::str(title),
            _ => prompt.clone(),
        };
        nodes.push(json!({
            "id": format!("t{n}"), "agent": agent, "prompt": prompt, "title": py::head(&title, 72),
            "deps": [], "local_state": local, "web": web, "inventory_filter": task["inventory_filter"],
        }));
        used.push(agent);
    }
    if live.is_some() && !nodes.is_empty() {
        let tasks_given = nodes.len();
        let mut slow = nodes
            .iter()
            .filter(|node| fleet.is_slow(&py::str(&node["agent"])))
            .count() as i64;
        for agent in &pool {
            if used.contains(agent) {
                continue;
            }
            if fleet.is_slow(agent) {
                if settings.swarm_max_cpu_nodes > 0 && slow >= settings.swarm_max_cpu_nodes {
                    continue;
                }
                slow += 1;
            }
            let mut copy = nodes[(nodes.len() - tasks_given) % tasks_given].clone();
            copy["id"] = format!("t{}", nodes.len() + 1).into();
            copy["agent"] = agent.as_str().into();
            nodes.push(copy);
            used.push(agent.clone());
        }
    }
    let web_ids: Vec<Value> = nodes
        .iter()
        .filter(|node| py::truthy(&node["web"]))
        .map(|node| node["id"].clone())
        .collect();
    // Local work that follows a web search needs its findings first.
    if !web_ids.is_empty() {
        for node in &mut nodes {
            if py::truthy(&node["local_state"]) {
                node["deps"] = web_ids.clone().into();
            }
        }
    }
    let titles: Vec<String> = unique
        .iter()
        .map(|task| py::head(&py::str_or_empty(&task["title"]), 60).to_owned())
        .collect();
    json!({"summary": py::head(&titles.join("; "), 200), "nodes": nodes})
}

/// `{"summary", "nodes"}` with one agent node per task. With `live_agents`, idle live agents also get a copy of a
/// task; None considers every registered agent. `include_research` admits agents marked `research_only`.
pub fn agent_dag_from_tasks(
    app: &Arc<App>,
    tasks: &[Value],
    live_agents: Option<&HashSet<String>>,
    include_research: bool,
) -> Value {
    let fleet = Fleet {
        registry: &app.part::<AgentRegistry>().all(),
        pick: &|role| pick_agent(app, role).0,
        dedup: &|pool| dedup_pool_by_target(app, pool),
        slow: &|endpoint| is_slow_lane_ep(app, endpoint),
    };
    let settings = app.part::<Settings>();
    build_dag(&fleet, &settings, tasks, live_agents, include_research)
}

/// Give the nodes of unreachable agents to live ones, idle ones first. Returns "id:old->new" for each.
pub(super) fn reroute_dead_nodes(
    dag: &mut Value,
    live: &HashSet<String>,
    registry: &Registry,
    pick: impl Fn(&str) -> String,
) -> Vec<String> {
    let nodes = dag.get_mut("nodes").and_then(Value::as_array_mut);
    let Some(nodes) = nodes.filter(|_| !live.is_empty()) else {
        return Vec::new();
    };
    let mut used: HashSet<String> = nodes
        .iter()
        .map(|node| py::str(&node["agent"]))
        .filter(|name| live.contains(name))
        .collect();
    let mut moved = Vec::new();
    for node in nodes {
        let old = py::str_or_empty(&node["agent"]);
        if old.is_empty() || live.contains(&old) {
            continue;
        }
        let up = || registry.keys().filter(|name| live.contains(*name));
        let new = up()
            .find(|name| !used.contains(*name))
            .or_else(|| up().next())
            .cloned()
            .unwrap_or_else(|| pick(""));
        moved.push(format!("{}:{old}->{new}", py::str(&node["id"])));
        node["agent"] = new.as_str().into();
        used.insert(new);
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry() -> Registry {
        let rows = json!({
            "a": {"endpoint": "http://gpu"}, "b": {"endpoint": "http://cpu"},
            "c": {"endpoint": "http://cpu2"}, "r": {"endpoint": "http://gpu", "research_only": true},
            "off": {"fanout": "no"}, "d": {"endpoint": "http://gpu3"},
        });
        rows.as_object().cloned().unwrap()
    }

    fn names(live: &[&str]) -> HashSet<String> {
        live.iter().map(|name| (*name).to_owned()).collect()
    }

    /// Expected: the summary, then each node as "id agent deps: title", from Python's `_agent_dag_from_tasks` with
    /// the same agents and limits.
    #[test]
    fn each_task_gets_an_agent_of_its_own() {
        let app = App::for_test(
            "[ports]\nagent_pipe = 1\nllm_light = 2\npgvector = 3\n[dispatch]\nswarm_max_width = 3\nswarm_max_cpu_nodes = 1\n",
            &[],
        );
        let fleet = Fleet {
            registry: &registry(),
            pick: &|role| {
                if role.is_empty() {
                    "a".into()
                } else {
                    format!("picked-{role}")
                }
            },
            dedup: &<[String]>::to_vec,
            slow: &|endpoint| endpoint.contains("cpu"),
        };
        let mixed = json!([
            {"target_agent": "a", "refined_text": "look at it", "title": "one"},
            {"refined_text": "news thing", "web": true},
            {"title": "mine", "local_state": "yes"},
        ]);
        let messy = json!([
            {"target_agent": "a", "refined_text": "look at it", "title": "one"},
            {"target_agent": "a", "refined_text": "Look at it ", "title": "dup"},
            "junk", {"title": ""}, {"target_agent": "off", "title": "to off"}, {"title": "cut"},
        ]);
        let same =
            json!([{"title": "x", "target_agent": "a"}, {"title": "y", "target_agent": "a"}]);
        let role = json!([{"title": "x", "target_agent": "coder"}]);
        let everyone: &[&str] = &["a", "b", "c", "d", "r", "off"];
        // The title of the second task is the start of its prompt.
        let web = "Use your WEB tools (web_search / web_extract) to fetch CURRENT external ";
        let (web_b, web_d) = (format!("t2 b []: {web}"), format!("t5 d []: {web}"));
        let web_b = web_b.as_str();
        let (local, later) = (r#"t3 c ["t2"]: mine"#, r#"t3 c ["t2","t5"]: mine"#);
        for (label, tasks, live, research, summary, expected) in [
            (
                "distinct agents",
                &mixed,
                None,
                false,
                "one; ; mine",
                &["t1 a []: one", web_b, local][..],
            ),
            (
                "idle live agents get copies",
                &mixed,
                Some(everyone),
                false,
                "one; ; mine",
                &["t1 a []: one", web_b, local, "t4 d []: one"],
            ),
            (
                "research agents too",
                &mixed,
                Some(everyone),
                true,
                "one; ; mine",
                &["t1 a []: one", web_b, later, "t4 r []: one", &web_d],
            ),
            (
                "repeats, blanks and agents that take no task",
                &messy,
                Some(&["b", "d"]),
                false,
                "one; ; to off",
                &["t1 a []: one", "t3 b []: to off", "t3 d []: one"],
            ),
            (
                "nobody known to be up: every eligible agent counts",
                &same,
                Some(&[]),
                false,
                "x; y",
                &["t1 a []: x", "t2 b []: y", "t3 d []: x"],
            ),
            (
                "a role is not a name",
                &role,
                None,
                false,
                "x",
                &["t1 picked-coder []: x"],
            ),
        ] {
            let live = live.map(names);
            let settings = app.part::<Settings>();
            let tasks = tasks.as_array().unwrap();
            let dag = build_dag(&fleet, &settings, tasks, live.as_ref(), research);
            let nodes = dag["nodes"].as_array().unwrap().iter().map(|node| {
                let [id, agent, title] = ["id", "agent", "title"].map(|key| py::str(&node[key]));
                format!("{id} {agent} {}: {title}", node["deps"])
            });
            assert_eq!(nodes.collect::<Vec<_>>(), expected, "{label}");
            assert_eq!(dag["summary"], summary, "{label}");
        }

        let dag = json!({"nodes": [
            {"id": "1", "agent": "a"}, {"id": "2", "agent": "x"}, {"id": "3", "tool": "k"},
            {"id": "4", "agent": "y"},
        ]});
        for (live, expected) in [
            (&["a", "d"][..], &["2:x->d", "4:y->a"][..]),
            (&["a", "x", "y"], &[]),
            (&[], &[]),
        ] {
            let mut dag = dag.clone();
            let moved = reroute_dead_nodes(&mut dag, &names(live), &registry(), |_| "a".to_owned());
            assert_eq!(moved, expected, "live: {live:?}");
            assert_eq!(
                dag["nodes"][2],
                json!({"id": "3", "tool": "k"}),
                "live: {live:?}"
            );
        }
    }
}
