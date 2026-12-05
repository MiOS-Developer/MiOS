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

/** One [portal.home].nav page: its sidebar group, the [ports] keys whose web app lives there, its Cockpit page. */
export interface NavItem {
  id: string;
  label: string;
  group?: string;
  services?: string[];
  cockpit?: string;
}

/** The glass tokens of [theme.shell] and the window rounding, as the page uses them. */
export interface Glass {
  radius: number;
  inset: number;
  fill: number;
  outline: number;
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
  pins?: string[];
  /** [portal.home].served: the web apps the Remote desktops page lists with their addresses ([tailscale.services] labels). */
  served?: { label: string; service: string }[];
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
  /** [portal.home.ide_open]; absent from a Portal server older than it. */
  ide_open?: IdeOpen;
}

/**
 * One native "Open in IDE" link: a template over {authority}, {path} and {command}, never a secret. copy: the button copies the
 * phone client's command and opens the link, for an app that runs a command from a link only with its own key.
 */
export interface IdeLink {
  id: string;
  label: string;
  template: string;
  copy: boolean;
}

/**
 * Where an editor's ssh-remote link opens ([portal.home.ide_open].targets): port 0 = the ssh port of the IDE target's
 * tunnel (the machine), else that port on the same host (the IDE container's ssh); path = the workspace there.
 */
export interface IdeTarget {
  id: string;
  label: string;
  port: number;
  path: string;
}

/** [portal.home.ide_open]: the native links, which ones each platform offers, the workspace path on the host and the targets. */
export interface IdeOpen {
  links: IdeLink[];
  platforms: Record<string, string[]>;
  path: string;
  /** Absent from a Portal server older than it: the one target is then the machine at path. */
  targets?: IdeTarget[];
}

export interface HostStats {
  host?: string;
  load?: string[];
  cpu?: number;
  mem_used_pct?: number;
  mem_total_gb?: number;
  uptime_s?: number;
  os?: string;
  kernel?: string;
  model?: string;
  cpu_model?: string;
  swap_used_pct?: number;
  /** Counters since boot: the page turns two samples into a rate. */
  cpu_ticks?: [number, number];
  net_bytes?: [number, number];
  disk_bytes?: [number, number];
}

/** A mounted file system; size_gb and used_pct are null for a network one (a dead server would hang the probe). */
export interface Volume {
  mount: string;
  source: string;
  type: string;
  size_gb: number | null;
  used_pct: number | null;
  network: boolean;
}

export interface NetInterface {
  name: string;
  state: string;
  speed_mbps: number | null;
  addresses: string[];
  rx: number;
  tx: number;
}

export interface ContainerState {
  name: string;
  state: string;
  image: string;
  ports: number[];
}

export interface Account {
  name: string;
  full: string;
  uid: number;
  admin: boolean;
  role: string;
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
  desc?: string;
  result?: string;
  /** The start conditions that were not met, as the unit file states them. */
  unmet?: string[];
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
  /** Surfaces still waiting to take a changed password (mios-credential apply): since when, and why. */
  credentials_pending?: Record<string, { since: number; why: string }>;
  /** [portal.app].install_steps. */
  app?: { steps: InstallStep[] };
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
    /** null: the probe did not answer, so the page says so instead of showing an empty list. */
    volumes?: Volume[] | null;
    network?: NetInterface[] | null;
    containers?: ContainerState[] | null;
    accounts?: Account[] | null;
    failed_units?: string[] | null;
    /** Whether another machine's Portal answers, by MagicDNS name or address. */
    portals?: Record<string, Probe>;
  };
}

/** What GET /portal/status tells the Updates page about this machine's image. */
export interface SpecNode {
  local: boolean;
  state: string;
  mios_version: string | null;
  os_version: string | null;
  image_ref: string | null;
  bootc_state: string;
  booted_image: string | null;
  booted_digest: string | null;
  staged_image: string | null;
  rollback_image: string | null;
  git_head: string | null;
  git_branch: string | null;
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
  /** The Tailscale Service carrying the same server, host:port (rdp-gnome.<tailnet>:8340). */
  service?: string | null;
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
  /** Does its Portal answer? null: not asked (this machine, offline, Windows). */
  portalUp: boolean | null;
}

export interface UnitRow {
  key: string;
  unit: string;
  load: string;
  active: string;
  sub: string;
  file: string;
  tone: Tone;
  desc: string;
  /** Why it is off, in words; "" while it runs. */
  reason: string;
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
  /** The one page that lists it. */
  page: string;
  /** Why it is off, in words; "" while it answers. */
  off: string;
}

/** Something on this machine a person should know about, with the page that shows more. */
export interface InstallStep {
  platform: string;
  steps: string;
}

export interface Notice {
  tone: Tone;
  text: string;
  page: string;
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
  off: string;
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
  pins: string[];
  volumes: Volume[] | null;
  network: NetInterface[] | null;
  containers: ContainerState[] | null;
  accounts: Account[] | null;
  failed: string[] | null;
  notices: Notice[];
  /** Web addresses this machine publishes on the tailnet. */
  published: { label: string; href: string }[];
  /** This machine's image; undefined while loading, null when GET /portal/status has no answer. */
  spec: SpecNode | null | undefined;
  /** False until the first facts arrive: pages then say they are loading. */
  ready: boolean;
  suffix: string;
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
    /** The Portal's own address (its tailnet route), to install it as an app. */
    portal: string;
    install: InstallStep[];
    /** The other web apps this machine serves, each with its address. */
    served: DesktopAddress[];
  };
  chat: string;
}

/**
 * A native "Open in IDE" link: href opens the app with the IDE; for a copy link href is "" and the button copies copy
 * (the phone client's command) and opens the app at open.
 */
export interface NativeLink {
  id: string;
  label: string;
  href: string;
  copy: string;
  open: string;
  /** The target's label ([portal.home.ide_open].targets) while there is more than one; "" for a copy link. */
  target: string;
  /** user@host:port this link signs in to; "" for a copy link. */
  ssh: string;
}

/** One host's IDE (code-server): its tailnet URL, the ssh tunnel and the URL that opens, the phone client's command, the native links. */
export interface IdeTile {
  id: string;
  label: string;
  href: string;
  tunnel: string;
  local: string;
  client: string;
  clientLabel: string;
  note: string;
  /** user@host:port the editor's ssh signs in to, from the tunnel; "" without one. */
  ssh: string;
  native: NativeLink[];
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
  /** The addresses behind the actions, to copy into another device or a native client; `kind` is the action kind each comes from. */
  addresses: DesktopAddress[];
}

/** One address of a desktop option: a full-screen or browser link, or host:port for a native RDP, VNC or Moonlight client. */
export interface DesktopAddress {
  kind: DesktopAction["kind"];
  label: string;
  value: string;
  /** Only reachable on the tailnet (a *.ts.net name or a 100.64.0.0/10 address). */
  tailnet: boolean;
}

export interface DesktopView {
  host: string;
  state: string;
  detail: string;
  delivery: string[];
  options: DesktopOption[];
}
