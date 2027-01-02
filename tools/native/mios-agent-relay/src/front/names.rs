// AI-hint: Tool names and bounds the worker launcher, relay mail and MCP application share.
// AI-related: tools/native/mios-agent-relay/src/front/mod.rs
pub const CONTEXT: &str = "mios_tmux_worker_context";
pub const LAUNCH: &str = "mios_tmux_worker_launch";
pub const STATUS: &str = "mios_tmux_worker_status";
pub const SELF: &str = "mios_agent_worker_context";
pub const STOP_WORKER: &str = "mios_tmux_worker_stop";
pub const START: &str = "mios_tmux_fleet_start";
pub const STOP: &str = "mios_tmux_fleet_stop";
pub const ADOPT: &str = "mios_tmux_worker_adopt";
pub const TOOL_NAMES: [&str; 8] = [
    CONTEXT,
    LAUNCH,
    STATUS,
    SELF,
    START,
    STOP,
    STOP_WORKER,
    ADOPT,
];
pub const LANE_VIEWER: &str = "/usr/libexec/mios/mios-lane-view";
/// The native allocator's hard slot bound; viewer tiles never take a worker position within it.
pub const VIEWER_SLOT_BUDGET: i64 = 64;
pub const ADOPT_FIELDS: [&str; 7] = [
    "lane_id", "worktree", "pid", "log_path", "harness", "model", "caption",
];
pub const WORKER_MAIL: [&str; 3] = ["mios_agent_send", "mios_agent_receive", "mios_agent_ack"];
pub const WORKER_READ: [&str; 3] = ["mios_agent_list", "mios_agent_observe", "mios_agent_probe"];
pub const HEAD_ONLY_TOOLS: [&str; 2] = ["mios_agent_next", "mios_agent_plan"];
pub const LIST_ARGS: [&str; 2] = ["online_only", "limit"];
pub const LIST_LIMIT_DEFAULT: &str = "25";
pub const LIST_LIMIT_MAX: i64 = 100;
pub const GOAL_DISPATCH_PROTOCOL: &str = "exact-goal-v1";
pub const HELD_LAUNCH_ENV: &str = "MIOS_HELD_LAUNCH";
pub const PANE_TAGS: [&str; 3] = ["@mios-agent-kind", "@mios-agent-role", "@mios-agent-state"];
