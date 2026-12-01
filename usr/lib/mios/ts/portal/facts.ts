// AI-hint: The MiOS Portal home's data contract: the facts agent-pipe serves at GET /portal/home.json (a whitelisted projection of the layered mios.toml plus live probes) and GET /portal/home/desktops, and the view model the Portal builds from them. Types only, plus the payload object names.
// AI-related: /usr/lib/mios/agent-pipe/mios_pipe/routing/portal_home.py, /usr/lib/mios/ts/portal/view.ts, /usr/lib/mios/ts/portal/render.ts, /usr/share/mios/mios.toml [portal.home]
// AI-functions: FACTS_OBJECT, DESKTOPS_OBJECT

export const FACTS_OBJECT = "mios.portal.home.facts";
export const DESKTOPS_OBJECT = "mios.portal.home.desktops";

/** One [tailscale.serve.routes.<id>] row, credential names and probe lists dropped. */
export interface Route {
  enabled: boolean;
  proto: string;
  path: string;
  front_door: boolean;
  upstream: string;
  require_auth: boolean;
}

export interface NavItem {
  id: string;
  label: string;
}

/** [portal.home] as agent-pipe resolves it from the layered SSOT. */
export interface HomeConfig {
  title: string;
  refresh_s: number;
  phone_max_px: number;
  nav: NavItem[];
  lanes: string[];
  hide_apps: string[];
  labels: Record<string, string>;
  category_labels: Record<string, string>;
  app_paths: Record<string, string>;
  hosts_show_offline: boolean;
}

/** One [[terminal.sessions.peers]] row: identity files and known_hosts paths never leave the server. */
export interface Peer {
  node: string;
  label: string;
  backend: string;
  address: string;
}

export interface Ssot {
  home: HomeConfig;
  public_host: string;
  ports: Record<string, number>;
  port_categories: Record<string, { members: string[]; doc: string }>;
  serve: { enabled: boolean; routes: Record<string, Route> };
  services: { enabled: boolean; items: Record<string, { enabled: boolean; routes: string[] }> };
  urls: Record<string, string>;
  units: Record<string, string>;
  peers: Peer[];
  host_tags: string[];
  node_os: string[];
  remote_sessions: boolean;
}

export interface HostStats {
  host?: string;
  load?: string[];
  cpu?: number;
  mem_used_pct?: number;
  mem_total_gb?: number;
  uptime_s?: number;
}

export interface TailnetNode {
  name: string;
  dns_name: string;
  os: string;
  tags: string[];
  online: boolean;
  address: string;
}

export interface Tailnet {
  suffix: string;
  self: TailnetNode | null;
  peers: TailnetNode[];
}

export interface UnitState {
  load: string;
  active: string;
  sub: string;
  file: string;
}

export interface Probe {
  ok: boolean;
  ms: number;
  status?: number;
  models?: string[];
}

export interface TmuxSession {
  name: string;
  windows: number;
  attached: boolean;
  unavailable?: string;
}

/** One node of `miosd sessions --list` (the global selector's inventory). */
export interface SessionNode {
  name: string;
  address: string;
  local: boolean;
  online: boolean;
  error: string | null;
  sessions: TmuxSession[];
}

export interface DesktopSystem {
  selector: string;
  label: string;
  ready: boolean;
  remote: boolean;
  operator: boolean;
  error: string;
}

export interface NestedSession {
  seat: string;
  user: string;
  target: string;
  sessions: TmuxSession[];
}

/** The operator's published session inventory: state is ok, stale, absent, refused, corrupt or unavailable. */
export interface SessionsSnapshot {
  state: string;
  detail: string;
  age_s: number | null;
  nodes: SessionNode[];
  systems: DesktopSystem[];
  nested: NestedSession[];
}

export interface Facts {
  object: string;
  ts: number;
  user: string;
  request: { host: string; scheme: string };
  proxy_ports: number[];
  ssot: Ssot;
  probes: {
    host: HostStats;
    tailnet: Tailnet | null;
    units: Record<string, UnitState>;
    lanes: Record<string, Probe>;
    apps: Record<string, Probe>;
    sessions: SessionsSnapshot;
  };
}

/** A credential-free launch target from `miosd remote-session resolve` ([remote.sessions]). */
export interface Target {
  entry: string;
  label: string;
  transport: string | null;
  host: string;
  session?: string | null;
  account?: string | null;
  app?: string | null;
  rdp_file?: string | null;
  browser?: string | null;
  note?: string | null;
  warning?: string | null;
  /** A web app's (the IDE's) ssh port forward, the URL it opens on the client, and the phone client's command. */
  tunnel?: string | null;
  local?: string | null;
  client_label?: string | null;
  client?: string | null;
}

export interface CatalogueEntry {
  id: string;
  label: string;
  type: string;
  transports: string[];
  delivery?: string[];
}

export interface CatalogueTransport {
  id: string;
  label: string;
}

/** One option of `mios-rdp windows-sessions`: stream first, then RDP as the console user, then other accounts. */
export interface WindowsOption {
  id: string;
  label: string;
  transport: string;
  address?: string;
  uri?: string;
  user?: string;
  default?: boolean;
  reconnects?: boolean;
  explicit?: boolean;
  disconnects?: string | null;
  warning?: string;
  /** Added by agent-pipe from `mios-rdp windows-sessions --rdp-file <id>`. */
  rdp_file?: string;
}

export interface WindowsSessions {
  host: string;
  console_user: string | null;
  probed: boolean;
  options: WindowsOption[];
}

export interface DesktopFacts {
  object: string;
  host: string;
  state: string;
  detail: string;
  catalogue: { entries: CatalogueEntry[]; transports: CatalogueTransport[] } | null;
  targets: Target[];
  windows: WindowsSessions | null;
}

/** How a resolved link reaches its upstream. */
export type Via = "serve" | "public" | "host-port" | "localhost" | "proxy" | "service";

export interface Link {
  href: string;
  via: Via;
}

export type Tone = "ok" | "bad" | "warn" | "muted";

export interface HostRow {
  name: string;
  label: string;
  dns: string;
  address: string;
  os: string;
  kind: "mios" | "windows";
  tags: string[];
  online: boolean;
  self: boolean;
  configured: boolean;
  portal: string;
  terminal: string;
  ssh: string;
}

export interface UnitRow {
  key: string;
  unit: string;
  load: string;
  active: string;
  sub: string;
  file: string;
  tone: Tone;
}

export interface AppTile {
  id: string;
  label: string;
  category: string;
  port: number;
  primary: Link;
  alternates: Link[];
  requireAuth: boolean;
  tone: Tone;
  ms: number | null;
  unit: UnitRow | null;
}

export interface AppGroup {
  category: string;
  label: string;
  doc: string;
  tiles: AppTile[];
}

export interface LaneRow {
  key: string;
  label: string;
  port: number;
  tone: Tone;
  ms: number | null;
  models: string[];
  unit: UnitRow | null;
}

export interface TerminalNode {
  name: string;
  online: boolean;
  local: boolean;
  error: string;
  sessions: TmuxSession[];
  web: string;
  ssh: string;
  portal: string;
}

export interface LocalTerminal {
  key: string;
  label: string;
  port: number;
  embed: string;
  tone: Tone;
}

export interface View {
  title: string;
  user: string;
  self: HostRow;
  hosts: HostRow[];
  nav: NavItem[];
  refresh_s: number;
  phone_max_px: number;
  host: HostStats;
  lanes: LaneRow[];
  groups: AppGroup[];
  units: UnitRow[];
  terminals: {
    state: string;
    detail: string;
    age_s: number | null;
    nodes: TerminalNode[];
    local: LocalTerminal[];
  };
  desktops: {
    remote_sessions: boolean;
    systems: DesktopSystem[];
    nested: NestedSession[];
    hosts: HostRow[];
  };
  chat: string;
}

/** One host's IDE (code-server): its tailnet URL, the ssh tunnel and the URL that opens, the phone client's command. */
export interface IdeTile {
  id: string;
  label: string;
  href: string;
  tunnel: string;
  local: string;
  client: string;
  clientLabel: string;
  note: string;
}

/** One way to open a desktop session: an app URI, a generated .rdp file or a browser stream. */
export interface DesktopAction {
  kind: "app" | "rdp-file" | "browser";
  label: string;
  href: string;
  file: string;
  filename: string;
}

export interface DesktopOption {
  id: string;
  label: string;
  group: string;
  transport: string;
  note: string;
  warning: string;
  isDefault: boolean;
  actions: DesktopAction[];
}

export interface DesktopView {
  host: string;
  state: string;
  detail: string;
  delivery: string[];
  options: DesktopOption[];
}
