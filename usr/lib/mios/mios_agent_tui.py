# AI-hint: Shared fixed-table widgets for the unified MiOS Monitor; presentation never consumes or acknowledges relay messages.
# AI-related: /usr/libexec/mios/mios-mon.py, /usr/libexec/mios/mios-mcp-server, /usr/lib/mios/mios_tui_design.py, /usr/lib/mios/agent-pipe/test_mios_agent_tui.py
# AI-functions: clean, peer_name, sync_rows, set_table_header, monitor_palette, glyph_set, host_sample, turn_tally, monitor_line, ClientTable, ClientView, AgentView, SystemSummary

import asyncio
import hashlib
import json
import locale
import math
import os
from pathlib import Path
import subprocess
import time
import re
import unicodedata

from mios_toml import colors, load_merged
import mios_tui_design as _design
from rich.text import Text
from textual import on
from textual.binding import Binding
from textual.coordinate import Coordinate
from textual.geometry import Size
from textual.containers import Horizontal, Vertical, VerticalScroll
from textual.screen import ModalScreen
from textual.message import Message
from textual.widgets import Button, DataTable, Input, Static


def _theme_css(css):
    """Resolve each widget color from the same layered SSOT as the parent app."""
    palette = colors(data=load_merged())
    return re.sub(r"@MIOS:([a-z]+)@", lambda match: palette[match[1]], css)


def clean(value, limit=100):
    """Render peer metadata literally, excluding terminal and bidi controls."""
    return "".join(c for c in str(value) if not unicodedata.category(c).startswith("C"))[:limit]


def peer_name(row):
    kind = clean(row.get("kind", "agent"), 12).capitalize()
    label = clean(row.get("label", ""))
    if "·" in label:
        return f"{kind} {label.split()[-1]}"
    return label or kind


def sync_rows(table, rows, *, ordered=False):
    """Refresh keyed cells, keeping selection and the visible row independently."""
    previous = table.ordered_rows
    old_keys = [row.key.value for row in previous]
    selected_index = min(table.cursor_row, max(0, len(old_keys) - 1))
    selected = old_keys[selected_index] if old_keys else None
    x, y = table.scroll_x, table.scroll_y
    top_index, intra_row = 0, y
    for index, row in enumerate(previous):
        if intra_row < row.height:
            top_index = index
            break
        intra_row -= row.height
    else:
        top_index, intra_row = max(0, len(previous) - 1), 0

    wanted = {key for key, _ in rows}
    desired_order = [key for key, _ in rows]
    cursor_column = table.cursor_column
    # Preserve offscreen selection without queuing a cursor scroll.
    table.set_reactive(DataTable.cursor_coordinate, Coordinate(0, cursor_column))
    for key in list(table.rows):
        if key.value not in wanted:
            table.remove_row(key)
    columns = list(table.columns)
    for key, cells in rows:
        values = [Text(clean(cell), style=cell.style, overflow=cell.overflow) if isinstance(cell, Text)
                  else Text(clean(cell)) for cell in cells]
        if key in table.rows:
            for column, value in zip(columns, values):
                current = table.get_cell(key, column)
                # Compare Rich Text layout policy when switching row layouts.
                if current != value or (current.style, current.overflow) != (value.style, value.overflow):
                    table.update_cell(key, column, value)
        else:
            table.add_row(*values, key=key)

    if ordered and [row.key.value for row in table.ordered_rows] != desired_order:
        # Keep keyed geometry/data; duplicate first-cell labels have distinct Text objects.
        first = columns[0]
        rank = {id(table.get_cell(key, first)): index for index, key in enumerate(desired_order)}
        table.sort(first, key=lambda cell: rank[id(cell)])

    def survivor(index):
        if not old_keys:
            return None
        for key in old_keys[index:] + list(reversed(old_keys[:index])):
            if key in wanted:
                return key
        return None

    selected = selected if selected in wanted else survivor(selected_index)
    anchor = survivor(top_index)
    if selected is not None:
        table.set_reactive(DataTable.cursor_coordinate,
                           Coordinate(table.get_row_index(selected), cursor_column))
    table.refresh()
    if anchor is not None:
        current = table.ordered_rows
        anchor_index = table.get_row_index(anchor)
        # A removed top row falls forward to its next retained neighbour.
        residual = intra_row if old_keys[top_index] == anchor else 0
        y = sum(row.height for row in current[:anchor_index]) + min(residual, max(0, current[anchor_index].height - 1))
    table.scroll_to(x=x, y=y, animate=False, force=True, immediate=True)
    immediate = (table.scroll_x, table.scroll_y, table.cursor_coordinate)

    def restore_after_layout():
        # Respect cursor or viewport input that precedes this layout update.
        if (table.scroll_x, table.scroll_y, table.cursor_coordinate) == immediate:
            table.scroll_to(x=x, y=y, animate=False, force=True, immediate=True)

    table.call_after_refresh(restore_after_layout)


def set_table_header(table, show):
    """Change responsive chrome without Textual scrolling to an offscreen cursor."""
    if table.show_header == show:
        return
    width, height = table.virtual_size
    delta = table.header_height if show else -table.header_height
    # Keep header geometry/cache updates without overriding the reader's viewport input.
    table.set_reactive(DataTable.show_header, show)
    table.virtual_size = Size(width, max(0, height + delta))
    table._clear_caches()
    table.refresh(layout=True)


class ClientTable(DataTable):
    """Row-cursor table: a left click on any data cell selects its row.

    Newer Textual selects only when the clicked cell equals the cursor coordinate,
    column included, so clicking another row or cell could fail to activate it.
    """
    async def _on_click(self, event):
        meta = event.style.meta
        if (event.button == 1 and self.cursor_type == "row" and isinstance(meta.get("row"), int)
                and 0 <= meta["row"] < self.row_count and isinstance(meta.get("column"), int) and meta["column"] >= 0):
            self.cursor_coordinate = Coordinate(meta["row"], meta["column"])
        await super()._on_click(event)


_SHARED_TABLE_CSS = """
    ScrollBar { width: 1; min-width: 1; max-width: 1; background: transparent; }
    ScrollBar.-horizontal { height: 0; min-height: 0; display: none; }
    ScrollBar.-vertical { width: 1; min-width: 1; max-width: 1; background: transparent; }
    ScrollBarCorner { display: none; background: transparent; }
    ScrollBarThumb { background: @MIOS:accent@; color: @MIOS:accent@; }
    ScrollBarThumb:hover { background: @MIOS:warning@; }
    DataTable { height: auto; scrollbar-size: 0 0; scrollbar-size-vertical: 0; scrollbar-size-horizontal: 0;
        overflow-x: hidden; overflow-y: hidden; background: transparent; }
    DataTable > .datatable--header { background: @MIOS:accent@; color: @MIOS:fg@; text-style: bold; }
    DataTable > .datatable--odd-row, DataTable > .datatable--even-row { background: transparent; }
    DataTable > .datatable--cursor { background: @MIOS:accent@; color: @MIOS:fg@; }
"""


class ClientView(Vertical):
    """The same chooser is embedded in a head pane and in MiOS Monitor."""
    class Selected(Message):
        def __init__(self, name):
            super().__init__()
            self.name = name

    DEFAULT_CSS = _theme_css("""
    ClientView { height: 1fr; padding: 0 1; overflow-y: hidden; overflow-x: hidden; scrollbar-size-vertical: 1;
        scrollbar-size-horizontal: 0; scrollbar-background: transparent; scrollbar-color: @MIOS:accent@; background: transparent; }
    #client-intro { height: 2; }
    #client-table { height: 1fr; min-height: 0; overflow-y: auto; }
    #client-input, #client-status { height: 1; }
    #client-input { border: none; padding: 0; background: transparent; }
    #client-status { color: @MIOS:warning@; }
    """ + _SHARED_TABLE_CSS)

    def __init__(self, agents, **kwargs):
        super().__init__(**kwargs)
        self.probing = False
        self.agents = [row for row in agents if re.fullmatch(r"[a-z][a-z0-9_-]{0,31}", str(row.get("name", "")))]

    def compose(self):
        yield Static("Choose a head CLI.\nMCP connects visible workers.", id="client-intro", markup=False)
        yield ClientTable(id="client-table", cursor_type="row", zebra_stripes=True, show_row_labels=False)
        yield Input(placeholder="Client number / name", id="client-input")
        yield Static("Arrows + Enter · F1 refresh", id="client-status", markup=False)

    def on_resize(self, event):
        # Keep list scrolling independent and input in the pane on narrow viewports.
        self.query_one("#client-intro").display = self.size.height >= 5
        self.query_one("#client-status").display = self.size.height >= 2

    def on_mount(self):
        table = self.query_one(DataTable)
        for title, width in (("#", 2), ("Client", 10), ("Tools", 8)):
            table.add_column(title, width=width)
        self.sync_clients()

    def sync_clients(self):
        sync_rows(self.query_one(DataTable), [(row["name"], (index, row["name"],
                   "Missing" if not row.get("installed") else "MCP" if row.get("mcp") else "CLI"))
                   for index, row in enumerate(self.agents, 1)])

    def refresh_installations(self, probe):
        """Recheck only on request. Retain the chooser's allowed names and numeric shortcuts."""
        if self.probing:
            return
        self.probing = True
        self.query_one("#client-status", Static).update("Checking clients…")
        self.run_worker(self._probe_clients(probe), group="client-inventory")

    async def _probe_clients(self, probe):
        try:
            rows = (await asyncio.to_thread(probe))["agents"]
            if not isinstance(rows, list) or not all(isinstance(row, dict) and isinstance(row.get("name"), str)
                                                      and isinstance(row.get("installed"), bool) for row in rows):
                raise ValueError("Invalid client inventory")
            installed = {row["name"]: row["installed"] for row in rows}
        except Exception:
            if self.is_mounted:
                self.query_one("#client-status", Static).update("Refresh failed · F1 retry")
        else:
            if self.is_mounted:
                self.agents = [dict(row, installed=installed.get(row["name"], False)) for row in self.agents]
                self.sync_clients()
                self.query_one("#client-status", Static).update("Clients updated · F1 refresh")
        finally:
            self.probing = False

    def select_client(self, name):
        row = next((row for row in self.agents if row["name"] == name), None)
        if row is None or not row.get("installed"):
            self.query_one("#client-status", Static).update("Choose an installed client")
            return
        self.post_message(self.Selected(name))

    @on(Input.Submitted)
    def submitted(self, event):
        value = event.value.strip().lower()
        if value.isdecimal() and 1 <= int(value) <= len(self.agents):
            value = self.agents[int(value) - 1]["name"]
        self.select_client(value)

    @on(DataTable.RowSelected)
    def row_selected(self, event):
        self.select_client(event.row_key.value)

    def on_key(self, event):
        if event.key in {"up", "down"} and isinstance(self.app.focused, Input):
            self.query_one(DataTable).focus()
            event.stop()
            event.prevent_default()


class InventoryDetails(ModalScreen):
    """Full selected identities and parent/source metadata at any viewport size."""
    BINDINGS = [Binding("escape", "close", "Close", priority=True)]
    DEFAULT_CSS = _theme_css("""
    InventoryDetails { align: center middle; background: transparent; }
    InventoryDetails > Vertical { width: 90%; height: 80%; border: solid @MIOS:accent@; background: @MIOS:bg@; }
    InventoryDetails VerticalScroll { height: 1fr; padding: 1; }
    InventoryDetails Static { height: auto; }
    InventoryControls > Vertical { width: 100%; height: 100%; border: round @MIOS:accent@; }
    InventoryControls VerticalScroll { padding: 0 1; }
    InventoryControls Input, InventoryControls .scope-picker, InventoryControls Button { height: 1; min-height: 1; border: none; padding: 0; }
    InventoryControls Button { width: 1fr; min-width: 1; }
    InventoryDetails #close-inventory-detail { height: 1; min-height: 1; border: none; }
    """)
    def __init__(self, detail):
        super().__init__()
        self.detail = detail

    def compose(self):
        with Vertical():
            with VerticalScroll():
                yield Static(clean(self.detail, 4000).replace(" · ", "\n"), markup=False)
            yield Button("Close (Esc)", id="close-inventory-detail")

    def action_close(self):
        self.dismiss()

    @on(Button.Pressed, "#close-inventory-detail")
    def close_pressed(self, event):
        self.dismiss()


# Display broker receipt enums only; queue disappearance does not mean acknowledgment.
PEER_MAIL_DETAIL = {
    "submitted": "Peer mail: turn submitted",
    "terminal_unacked": "Peer mail: still unacked",
    "terminal_not_in_queue": "Peer mail: no longer queued",
}
MAIL_GLYPH, TURN_GLYPH = ({"queued": "Q", "received": "R", "unknown": "?"}, {"running": "▶", "waiting": "Ⅱ", "failed": "×", "completed": "✓", "blocked": "!", "paused": "⊘", "resuming": "↻", "interrupted": "↯"})


def workspace_labels(directory):
    """Join visible worker panes to their own current launch receipts only."""
    if not directory:
        return {}
    labels = {}
    try:
        rows = subprocess.run(["tmux", "list-panes", "-a", "-F",
                               "#{pane_id}\t#{@mios-worker-launch-id}\t#{@mios-task-caption}\t#{pane_title}"],
                              capture_output=True, text=True, timeout=1, check=False).stdout
    except (OSError, subprocess.TimeoutExpired):
        return labels
    for line in rows.splitlines():
        fields = line.split("\t", 3)
        if len(fields) != 4 or not re.fullmatch("[0-9a-f]{64}", fields[1]):
            continue
        pane, launch, caption, title = fields
        try:
            path = Path(directory) / "worker-launches" / (launch + ".json")
            if path.stat().st_size > 65536:
                continue
            receipt = json.loads(path.read_text())
            if not isinstance(receipt, dict) or receipt.get("launch_id") != launch or receipt.get("pane") != pane:
                continue
            task = receipt.get("current_task_id") or receipt.get("task_id")
            prefix = hashlib.sha256(f"{launch}:{task}".encode()).hexdigest()[:20] + ":"
            label = caption[len(prefix):] if caption.startswith(prefix) else title
            worker = receipt.get("worker_id")
            if isinstance(worker, str) and label:
                started = receipt.get("state") == "cli_started"
                identity = [receipt.get(k) for k in ("cli_pid", "cli_start", "generation")]
                interactive_mcp = (started and receipt.get("agent") == "agy" and receipt.get("execution") == "interactive"
                                   and all(identity) and receipt.get("interactive_mcp_cli") == identity and not receipt.get("paused")
                                   and not receipt.get("blocker") and not receipt.get("headless_status") and str(receipt.get("native_goal") or "").lower().split("_")[-1] not in ("paused", "blocked", "usagelimited", "budgetlimited")
                                   and receipt.get("interactive_mcp_evidence") == "context_receive_send_observed")
                labels[worker] = dict(name=clean(label, 48), state="" if interactive_mcp else clean(receipt.get("headless_status") or "unknown", 18),
                                      kind="Worker", task=clean(task), pane=pane, launch=launch,
                                      goal=clean(receipt.get("native_goal") or "", 40),
                                      checkout=clean(receipt.get("checkout_status") or "", 40),
                                      checkpoint=clean(receipt.get("checkpoint_revision") or "", 16),
                                      worktree=clean(receipt.get("worktree") or "", 180),
                                      blocker=clean(receipt.get("blocker") or "", 160),
                                      mcp_status="MCP observed" if interactive_mcp else "")
                peer_status = receipt.get("peer_wake_status")
                if started and isinstance(peer_status, str) and peer_status in PEER_MAIL_DETAIL:
                    labels[worker]["peer_mail"] = PEER_MAIL_DETAIL[peer_status]
        except (OSError, ValueError):
            continue
    return labels


def monitor_services():
    """Read local service manager state off the UI thread, without starting units."""
    result = {}
    for scope, units in (([], {"Daemon": "mios-daemon", "miosd": "miosd", "AI": "mios-ai-pod", "Pipe": "mios-agent-pipe"}),
                         (["--user"], {"Dispatch": "mios-workspace-dispatch"})):
        try:
            output = subprocess.run(["systemctl", *scope, "show", "--no-pager", "-p", "Id,ActiveState,UnitFileState,UnitFilePreset",
                                     *(unit + ".service" for unit in units.values())],
                                    capture_output=True, text=True, timeout=1, check=False).stdout
        except (OSError, subprocess.TimeoutExpired):
            output = ""
        states = {}
        for block in output.strip().split("\n\n"):
            fields = dict(line.split("=", 1) for line in block.splitlines() if "=" in line)
            state = fields.get("ActiveState", "unknown")
            if state == "inactive" and fields.get("UnitFileState") == "disabled":
                state = ("disabled by preset" if fields.get("UnitFilePreset") == "disabled"
                         else "disabled")
            states[fields.get("Id")] = state
        for label, unit in units.items():
            result[label] = states.get(unit + ".service", "unknown")
    return result


def service_strip(states, budget, palette):
    """Only show complete labels, with text and distinct glyphs for non-color terminals."""
    strip = Text()
    for name, state in states.items():
        symbol, color = {"disabled by preset": ("○", "muted"), "disabled": ("○", "muted"), "active": ("●", "success"), "inactive": ("○", "muted"),
                         "failed": ("×", "error"), "activating": ("◐", "warning"),
                         "deactivating": ("◑", "warning")}.get(state, ("?", "warning"))
        segment = f"  {symbol} {name} {state}"
        if len(strip) + len(segment) <= budget:
            strip.append(segment, style=palette[color])
    return strip

STALE_AFTER_S = 10.0
_GLYPHS = {
    "uni": dict(sep=" │ ", sep_tight="│", head="╭ ", tail=" ╮", ok="●", off="○", bad="×", warn="◐", unk="?",
                run="▶", wait="Ⅱ", block="!", stale="◌", review="●", net="⇅", dash="—", ell="…"),
    "asc": dict(sep=" | ", sep_tight="|", head="( ", tail=" )", ok="*", off="o", bad="x", warn="~", unk="?",
                run=">", wait="=", block="!", stale=".", review="*", net="net", dash="-", ell="~"),
}
_DAEMON_STATES = {
    "active": ("ok", "success", "active"), "failed": ("bad", "error", "failed"),
    "activating": ("warn", "warning", "starting"), "deactivating": ("warn", "warning", "stopping"),
    "reloading": ("warn", "warning", "reloading"), "inactive": ("off", "muted", "off"),
    "disabled": ("off", "muted", "disabled"), "disabled by preset": ("off", "muted", "preset"),
}


def monitor_palette(scheme=None, palette=None, data=None):
    """Shared light/dark monitor tokens sourced from mios_tui_design and mios.toml."""
    return _design.tokens(palette=palette, scheme=scheme, data=data)


def glyph_set(ascii_only=None, env=None):
    """Unicode unless the locale/terminal cannot draw it (narrow SSH, TERM=linux/dumb, MIOS_ASCII=1, NO_UNICODE)."""
    if ascii_only is None:
        m = _design.mode(env=env)
        ascii_only = m == "ascii" or (env is None and not (os.environ.get("MIOS_TUI_GLYPHS") or "").strip()
                                      and "utf" not in (locale.getpreferredencoding(False) or "").lower())
    return _GLYPHS["asc" if ascii_only else "uni"]


def host_sample(root="/"):
    """Cheap, unprivileged host read; a missing source stays None and is shown as unknown, never as healthy."""
    def read(path):
        try: return Path(root, path.lstrip("/")).read_text()
        except OSError: return None
    out = dict(at=time.time(), psi=None, mem=None, net=None)
    match = re.search(r"some avg10=([0-9.]+)", read("/proc/pressure/cpu") or "")
    if match and math.isfinite(float(match[1])) and float(match[1]) >= 0.0:
        out["psi"] = float(match[1])
    mem = dict(re.findall(r"^(MemTotal|MemAvailable):\s+(\d+)", read("/proc/meminfo") or "", re.M))
    if mem.get("MemTotal") and mem.get("MemAvailable") and int(mem["MemTotal"]) > 0:
        out["mem"] = max(0, min(100, round(100 * (1 - int(mem["MemAvailable"]) / int(mem["MemTotal"])))))
    try:
        ifaces = [d for d in Path(root, "sys/class/net").iterdir() if d.name != "lo"]
        if not ifaces:
            out["net"] = False
        else:
            states = []
            for d in ifaces:
                try: states.append((d / "operstate").read_text().strip().lower() == "up")
                except OSError: continue
            if states:
                out["net"] = any(states)
    except OSError:
        pass
    return out


def _stale_report(row):
    return row.get("stale", False) is not False


def latest_parent_mail(snapshot, row):
    agent, parent = row.get("agent_id"), row.get("parent_agent_id")
    if not isinstance(agent, str): return ""
    if not isinstance(parent, str) or not parent or row.get("online") is not True or _stale_report(row): return "unknown"
    messages = snapshot.get("messages") if isinstance(snapshot, dict) and not _stale_report(snapshot) else None
    if not isinstance(messages, list): return "unknown"
    incoming = [m for m in messages if isinstance(m, dict) and isinstance(m.get("message_id"), str) and m.get("message_id") and m.get("to") == agent and m.get("from") == parent and m.get("status") in ("queued", "received") and type(m.get("created")) is int]
    latest = max((m["created"] for m in incoming), default=None)
    current = [m for m in incoming if m["created"] == latest] if latest is not None else []
    return current[0]["status"] if len(current) == 1 else "unknown"


def turn_tally(snapshot, labels=None):
    """Count fresh live turn reports; running labels require an authoritative row.turn."""
    tally = dict(running=0, waiting=0, blocked=0, stale=0, review=0)
    if not isinstance(snapshot, dict) or not isinstance(snapshot.get("agents"), list):
        return tally
    labels = labels if isinstance(labels, dict) else {}
    snap_stale = _stale_report(snapshot)
    for row in snapshot["agents"]:
        if not isinstance(row, dict):
            continue
        agent_id = row.get("agent_id")
        label = labels.get(agent_id) if isinstance(agent_id, str) else None
        raw_turn = row.get("turn", label.get("state", "") if isinstance(label, dict) else "")
        has_row_turn = "turn" in row and isinstance(raw_turn, str) and clean(raw_turn, 24) == raw_turn
        turn = clean(raw_turn, 24).strip().lower() if isinstance(raw_turn, str) else ""
        row_stale = _stale_report(row)
        if snap_stale or row_stale or row.get("online") is not True:
            tally["stale"] += bool(turn or row_stale or snap_stale)
            continue
        if turn == "running":
            tally["running" if has_row_turn and all(row[k] is True for k in ("verified", "turn_verified") if k in row) else "stale"] += 1
        elif turn in ("waiting", "paused"): tally["waiting"] += 1
        elif turn in ("blocked", "failed"): tally["blocked"] += 1
        elif turn in ("stale", "unknown"): tally["stale"] += 1
        if turn in ("completed", "review", "ready_for_review") or row.get("review") is True:
            tally["review"] += 1
    return tally


def _num(v, lo=0.0, hi=None):
    return v if isinstance(v, (int, float)) and not isinstance(v, bool) and math.isfinite(v) and v >= lo and (hi is None or v <= hi) else None


def monitor_line(sample, states, snapshot, labels, width, palette=None, now=None, ascii_only=None, scheme=None):
    """One adaptive row: reflows across narrow SSH, portrait, desktop and 4K without false health, clipping or private logs."""
    width = int(width or 0)
    if width <= 0:
        return Text()
    pal, g, now = monitor_palette(scheme=scheme, palette=palette), glyph_set(ascii_only), time.time() if now is None else now
    raw_at = _num(sample.get("at"), -1e18) if isinstance(sample, dict) else None
    age = max(0.0, now - raw_at) if raw_at is not None and (now - raw_at) >= -2.0 else None
    host_fresh = age is not None and age <= STALE_AFTER_S
    snap = snapshot if isinstance(snapshot, dict) else {}
    snap_at = _num(snap.get("at", snap.get("sampled_at")), -1e18)
    snap_expired = snap_at is not None and ((now - snap_at) < -2.0 or (now - snap_at) > STALE_AFTER_S)
    relay_stale = not snap or _stale_report(snap) or snap_expired
    fresh = host_fresh and not relay_stale
    sample = sample if isinstance(sample, dict) else {}
    agents = snap.get("agents") if isinstance(snap.get("agents"), list) else []
    online = sum(isinstance(r, dict) and r.get("online") is True and not _stale_report(r) for r in agents)
    tally = turn_tally({**snap, "stale": True} if relay_stale and snap else snap, labels)
    tier = "4k" if width >= 160 else "desktop" if width >= 96 else "portrait" if width >= 56 else "narrow"
    use_sep = g["sep"] if tier in ("4k", "desktop") or width >= 48 else g["sep_tight"]

    relay_txt = ((f"relay ?/{len(agents)}" if tier == "portrait" else f"relay unknown / {len(agents)}" if width >= 40 else f"R ?/{len(agents)}")
                 if relay_stale else (f"relay {online}/{len(agents)}" if tier == "portrait" else f"relay {online} online / {len(agents)}" if width >= 40 else f"R {online}/{len(agents)}"))
    segs = [[(relay_txt, "warning" if relay_stale else "fg")]]
    active_turns = [(k, n, t, lbl) for k, n, t, lbl in (("run", "running", "success", "run"), ("wait", "waiting", "warning", "wait"),
                                                        ("block", "blocked", "error", "block"), ("stale", "stale", "muted", "stale")) if tally[n]]
    if not active_turns:
        segs.append([(f"{g['off']}0", "muted")])
    elif tier == "portrait":
        segs.append([span for i, (k, n, t, _) in enumerate(active_turns) for span in (((" ", "muted"), (f"{g[k]}{tally[n]}", t)) if i else ((f"{g[k]}{tally[n]}", t),))])
    else:
        segs.extend([[(f"{g[k]}{tally[n]} {lbl}" if tier == "4k" else f"{g[k]}{tally[n]}", t)] for k, n, t, lbl in active_turns])

    states_ok = fresh and isinstance(states, dict) and not states.get("stale")
    d_spans = [(f"{g[k]}{n} {d}" if tier == "4k" else f"{g[k]}{n}", t) for n in ("miosd", "AI")
               for raw in (states.get(n) if states_ok else None,)
               for k, t, d in (_DAEMON_STATES.get(raw, ("unk", "warning", "unknown")) if isinstance(raw, str) else ("unk", "warning", "unknown"),)]
    segs.append([d_spans[0], (" ", "muted"), d_spans[1]]) if tier == "portrait" else segs.extend([[s] for s in d_spans])
    segs.append([(f"age {int(age)}s" if age is not None and age < 100 else f"age {g['dash']}" if age is None else "age 99s+", "success" if fresh else "warning")])
    if tally["review"] and not relay_stale:
        dots = g["review"] * min(tally["review"], 4) + ("+" if tally["review"] > 4 else "")
        segs.append([(f"{dots} review {tally['review']}" if tier == "4k" else dots, "accent")])

    psi, mem = (_num(sample.get("psi"), 0.0) if host_fresh else None), (_num(sample.get("mem"), 0.0, 100.0) if host_fresh else None)
    net = sample.get("net") if host_fresh and isinstance(sample.get("net"), bool) else None
    segs.append([(f"cpu {g['dash'] if psi is None else f'{psi:.0f}%'}", "warning" if psi is None or psi >= 25 else "muted")])
    segs.append([(f"mem {g['dash'] if mem is None else f'{round(mem)}%'}", "warning" if mem is None or mem >= 90 else "muted")])
    nv = g["dash"] if net is None else ("up" if net else ("dn" if tier == "portrait" else "down"))
    net_txt = (f"{g['net']}{nv}" if g["net"] != "net" else f"net {nv}") if tier == "portrait" else (f"{g['net']} net {nv}" if tier == "4k" and g["net"] != "net" else f"{g['net']} {nv}")
    segs.append([(net_txt, "muted" if net is True else "warning")])

    def _fit(cap_b):
        kept, used, sw = [], cap_b, _design.width(use_sep)
        for seg in segs:
            need = sum(_design.width(t) for t, _ in seg) + (sw if kept else 0)
            if used + need <= width:
                kept.append(seg); used += need
        return kept

    cap_w = (_design.width(g["head"]) + _design.width(g["tail"])) if width >= 48 else 0
    kept = _fit(cap_w)
    if not kept and cap_w:
        cap_w, kept = 0, _fit(0)
    line = Text()
    if not kept:
        line.append(_design._clip("".join(t for t, _ in segs[0]), width, g["ell"]), style=pal.get(segs[0][0][1], pal["muted"]))
        return line
    if cap_w: line.append(g["head"], style=pal["muted"])
    for i, seg in enumerate(kept):
        if i: line.append(use_sep, style=pal["muted"])
        for t, tone in seg: line.append(t, style=pal.get(tone, pal["muted"]))
    if cap_w: line.append(g["tail"], style=pal["muted"])
    return line


class InventoryControls(InventoryDetails):
    """On-demand controls leave the entire workspace pane for inventory rows."""
    def __init__(self, view):
        super().__init__("")
        self.view = view

    def on_mount(self):
        self.query_one("#filter-rows", Input).focus()

    def compose(self):
        view = self.view
        with Vertical():
            with VerticalScroll():
                yield Input(value=view.query_one("#agent-search", Input).value,
                            placeholder="Filter by task, agent or source", id="filter-rows")
                with Horizontal(classes="scope-picker"):
                    for key in ("all", "agents", "sessions", "subagents"):
                        yield Button(key.capitalize(), id="pick-" + key)
                for key in ("relay-count", "worker-count", "receipt", "agent-error"):
                    yield Static(view.query_one("#" + key, Static).render(), markup=False)
                yield Static("● Online   M MCP observed   Q queued   R received   ? unknown   ○ Offline   ↳ Worker   ▶ Running   Ⅱ Waiting")
                yield Static("F3 System   F6 Scope   F7 Refresh   Click / Enter Details   Esc Close")

    @on(Input.Submitted, "#filter-rows")
    def apply_filter(self, event):
        self.view.query_one("#agent-search", Input).value = event.value
        self.dismiss()

    @on(Button.Pressed)
    def pick(self, event):
        if (event.button.id or "").startswith("pick-"):
            self.view.set_scope(event.button.id[5:])
            self.dismiss()


class AgentView(Vertical):
    """Search every reported registration, session and child without row caps."""
    DEFAULT_CSS = _theme_css("""
    AgentView { height: 1fr; padding: 0 1; overflow: hidden; background: transparent; }
    AgentView #relay-count, AgentView #worker-count, AgentView #receipt,
    AgentView #agent-error { height: 1; }
    AgentView #inventory-scopes { height: 1; }
    /* IDs outrank Textual's Button.-style-default borders, which would consume the one-row height. */
    AgentView #inventory-scopes Button { height: 1; min-width: 1; width: 1fr; border: none; padding: 0; background: transparent;
        text-wrap: nowrap; text-overflow: clip; }
    AgentView #inventory-scopes Button.scope-selected { background: @MIOS:accent@; color: @MIOS:fg@; }
    AgentView #agent-search { height: 1; border: none; padding: 0; background: transparent; }
    AgentView DataTable:focus > .datatable--cursor { text-style: bold reverse; }
    AgentView #agent-search:focus { text-style: underline; }
    AgentView #peer-table { height: 1fr; min-height: 1; overflow-y: auto; overflow-x: hidden;
        scrollbar-size-vertical: 1; scrollbar-size-horizontal: 0; background: transparent; }
    AgentView DataTable > .datatable--header { background: @MIOS:accent@; color: @MIOS:fg@; text-style: bold; }
    AgentView DataTable > .datatable--cursor { background: @MIOS:accent@; color: @MIOS:fg@; }
    AgentView #agent-detail { height: 2; color: @MIOS:muted@; overflow: hidden; }
    AgentView #receipt { color: @MIOS:muted@; }
    AgentView #agent-error { color: @MIOS:warning@; }
    """)
    BINDINGS = [("ctrl+f", "search", "Search"), ("f6", "next_scope", "Inventory scope"),
                ("f7", "refresh_inventory", "Refresh"), ("question_mark", "search", "Controls")]

    def __init__(self, observer, refresh_s=2, **kwargs):
        super().__init__(**kwargs)
        self.observer, self.refresh_s = observer, refresh_s
        self.refreshing = False
        self.refresh_paused = False
        self.snapshot = {}
        self.scope = "all"
        self.inventory = {}
        self.compact_rows = False
        self.worker_labels = {}
        self.service_states = {}
        self.service_check = 0.0
        self.host = None
        self.palette = monitor_palette(scheme="dark")

    def set_theme_mode(self, dark=True):
        """Switch top-bar and inventory tones between shared SSOT dark and light palettes."""
        self.palette = monitor_palette(scheme="dark" if dark else "light")
        if self.is_mounted:
            self.render_counts(self.size.width)
            if self.snapshot:
                self.render_rows()

    def action_refresh_inventory(self):
        if not self.refreshing and not self.refresh_paused:
            self.service_check = 0.0
            self.schedule_refresh()

    def compose(self):
        yield Static("Relay: loading", id="relay-count", markup=False)
        yield Static("Sessions and subagents: loading", id="worker-count", markup=False)
        with Horizontal(id="inventory-scopes"):
            for scope in ("all", "agents", "sessions", "subagents"):
                yield Button(scope.capitalize(), id="scope-" + scope, classes="scope-selected" if scope == "all" else "")
        yield Input(placeholder="Search name, ID, source or parent", id="agent-search")
        yield ClientTable(id="peer-table", cursor_type="row", zebra_stripes=True, show_row_labels=False)
        yield Static("Click row / Enter details · Arrows / PgUp / PgDn / Home / End · F6 scope", id="agent-detail", markup=False)
        yield Static("Receipts: read does not mean done", id="receipt", markup=False)
        yield Static("", id="agent-error", markup=False)

    def on_mount(self):
        table = self.query_one("#peer-table", DataTable)
        for title, width in (("Agent / session", 18), ("State", 8), ("Type", 8)):
            table.add_column(title, width=width)
        self.refresh_timer = self.set_interval(self.refresh_s, self.schedule_refresh)
        self.call_after_refresh(self.schedule_refresh)

    def set_refresh_paused(self, paused):
        self.refresh_paused = paused
        if paused:
            self.refresh_timer.pause()
        else:
            self.refresh_timer.resume()
            self.schedule_refresh()

    def schedule_refresh(self):
        if not self.refreshing and not self.refresh_paused:
            self.run_worker(self.refresh_snapshot(), group="snapshot", exit_on_error=False)

    async def refresh_snapshot(self):
        if self.refreshing or self.refresh_paused:
            return
        self.refreshing = True
        try:
            if time.monotonic() >= self.service_check:
                self.service_states = await asyncio.to_thread(monitor_services)
                self.service_check = time.monotonic() + 10
            if getattr(self.app, "pane_fill", False):
                directory = (self.app.ui_request or {}).get("state")
                self.worker_labels = await asyncio.to_thread(workspace_labels, directory)
            self.host = await asyncio.to_thread(host_sample)
            self.render_snapshot(await asyncio.to_thread(self.observer))
        except Exception:
            if self.refresh_paused:
                return  # Hidden meanwhile: the relay was not asked, so nothing is known to be wrong.
            # Never retain green live indicators when the source can no longer be read.
            stale = dict(self.snapshot)
            stale["stale"] = True
            self.render_snapshot(stale)
            self.query_one("#agent-error", Static).update("Relay unavailable · last snapshot; presence unknown")
        finally:
            self.refreshing = False

    def render_snapshot(self, snapshot):
        self.snapshot = snapshot
        self.render_counts(self.size.width)
        self.query_one("#receipt", Static).update("Per-agent mail: Q queued / R received / ? unknown")
        sources = snapshot.get("sources", [])
        unavailable = sum(row.get("state") not in ("ready", "missing", "unsupported") for row in sources)
        errors = snapshot.get("errors", [])
        self.query_one("#agent-error", Static).update(
            f"Coverage partial · {unavailable} pending/unavailable sources · {len(errors)} errors" if unavailable or errors
            else f"Sources: {len(sources)} · F6 scope · Ctrl+F search")
        self.adapt_columns(self.size.width)
        self.render_rows()

    def render_counts(self, width=None):
        snapshot = self.snapshot
        relay = self.query_one("#relay-count", Static)
        target = int(width) if width is not None else self.size.width
        budget = max(1, min(target - self.styles.padding.width, relay.content_size.width or target))
        relay.update(monitor_line(self.host, self.service_states, snapshot, self.worker_labels, budget, self.palette))
        sessions, children, panes = (len(snapshot.get(k, [])) for k in ("sessions", "subagents", "panes"))
        counts = f"Sessions: {sessions} · Subagents: {children} · Panes: {panes}"
        if _design.width(counts) > budget: counts = f"S {sessions} · Sub {children} · P {panes}"
        queued = sum(row.get("status") == "queued" for row in snapshot.get("messages", []))
        for extra in (f" · {queued} mail queued", " · F7 refresh"):
            if _design.width(counts + extra) <= budget: counts += extra
        self.query_one("#worker-count", Static).update(_design._clip(counts, budget, glyph_set()["ell"]) if _design.width(counts) > budget else counts)

    def render_rows(self):
        query = self.query_one("#agent-search", Input).value.casefold().strip()
        rows = {}
        snapshot = self.snapshot
        for category, key in (("agents", "agents"), ("sessions", "sessions"), ("sessions", "panes"), ("subagents", "subagents"), ("sources", "sources")):
            for row in snapshot.get(key, []):
                source = str(row.get("source", "local"))
                identity = row.get("agent_id") or row.get("session_id") or (row.get("source") if key == "sources" else None) or str(row.get("socket", "")) + str(row.get("pane", ""))
                row_key = source + ":" + ("agents" if row.get("agent_id") else "pane" if row.get("pane") else "session") + ":" + str(identity)
                parent = row.get("parent_agent_id") or row.get("parent_pane") or row.get("parent_pid") or "unknown"
                name = ("Source " + source if key == "sources" else "") or row.get("label") or row.get("session_name") or row.get("agent_kind") or row.get("command") or identity
                if row.get("pane"):
                    name = f"{row.get('role', 'Pane')} {row['pane']} {name}"
                stale = _stale_report(snapshot) or _stale_report(row)
                state = row.get("state", "Unknown").capitalize() if key == "sources" else "Unknown" if stale else ("Online" if row.get("online") else "Offline") if row.get("agent_id") else "Exited" if row.get("dead") else "Empty" if row.get("command") == "sleep" else "Detected"
                child = category == "subagents" or bool(row.get("parent_agent_id"))
                kind = ("Source" if key == "sources" else "AGY" if row.get("agent_id") and row.get("kind") == "agy"
                        else "Subagent" if child else "Agent" if row.get("agent_id") else "Pane" if row.get("pane") else "Session")
                scopes = {category}
                if child: scopes.add("subagents")
                if row_key in rows: scopes |= rows[row_key]["scopes"]
                detail = f"{identity} · source: {source} · parent: {parent} · Q:{row.get('pending', 0)} · {row.get('evidence', 'registration' if row.get('agent_id') else 'detected')}"
                mail_status = latest_parent_mail(snapshot, row) if row.get("agent_id") else ""
                detail += f" · Parent mail: {mail_status}" if mail_status else ""
                work = mcp_status = ""
                if state == "Online" and row.get("agent_id") in self.worker_labels:
                    detail += f" · registration: {name}"
                    meta = self.worker_labels[row["agent_id"]]
                    name, work = meta["name"], meta["state"]
                    mcp_status = meta.get("mcp_status") == "MCP observed"
                    work = "" if work == "running" and not turn_tally({"agents": [row]})["running"] else work
                    status = f"turn: {work}" if work else meta.get("mcp_status", "")
                    detail += f" · {status}" if status else ""
                    if meta.get("peer_mail") in PEER_MAIL_DETAIL.values():
                        # Put secondary detail first so compact rows retain it.
                        detail = meta["peer_mail"] + " · " + detail
                rows[row_key] = {"work": work, "mcp_status": mcp_status, "mail_status": mail_status, "cells": (name, state, kind), "detail": detail, "scopes": scopes, "search": f"{name} {detail}".casefold()}
        self.inventory = rows
        wanted = [(key, row["cells"]) for key, row in rows.items()
                  if (self.scope == "all" or self.scope in row["scopes"]) and (not query or query in row["search"])]
        wanted.sort(key=lambda item: (item[1][1] != "Online", item[1][1] == "Offline", str(item[1][0]).casefold(), item[0]))
        table = self.query_one("#peer-table", DataTable)
        if self.compact_rows:
            styled = []
            for key, (name, state, kind) in wanted:
                glyph, tone = {"Online": ("●", "success"), "Offline": ("○", "muted"),
                               "Detected": ("◆", "subtle"), "Exited": ("×", "error"),
                               "Empty": ("◇", "muted"), "Ready": ("●", "success")}.get(state, ("?", "warning"))
                role = {"AGY": "AGY", "Agent": "◉", "Subagent": "↳", "Pane": "▣", "Session": "▤", "Source": "◎"}.get(kind, "·")
                work = rows[key]["work"]
                activity = (("M" if getattr(self.app, "pane_fill", False) and rows[key]["mcp_status"] and not work else TURN_GLYPH.get(work, "?" if work else " "))
                           + (MAIL_GLYPH.get(rows[key]["mail_status"], "") if state == "Online" else ""))
                label = Text(str(name), style=self.palette[tone], overflow="ellipsis")
                styled.append((key, (label, f"{glyph}{activity}", role)))
            wanted = styled
        sync_rows(table, wanted, ordered=True)
        self.show_detail()

    @on(Button.Pressed)
    def select_scope(self, event):
        if event.button.id and event.button.id.startswith("scope-"):
            event.stop()
            self.set_scope(event.button.id.removeprefix("scope-"))

    def set_scope(self, scope):
        self.scope = scope
        for button in self.query("#inventory-scopes Button"):
            button.set_class(button.id == "scope-" + scope, "scope-selected")
        self.render_rows()
        self.query_one("#peer-table", DataTable).focus()

    def action_next_scope(self):
        scopes = ("all", "agents", "sessions", "subagents")
        self.set_scope(scopes[(scopes.index(self.scope) + 1) % len(scopes)])

    def action_search(self):
        if getattr(self.app, "pane_fill", False):
            self.app.push_screen(InventoryControls(self))
            return
        search = self.query_one("#agent-search", Input)
        if getattr(self.app, "desktop_panel", False):
            search.display = True
        search.focus()

    @on(Input.Changed, "#agent-search")
    def search_changed(self, event):
        self.render_rows()

    @on(Input.Submitted, "#agent-search")
    def search_submitted(self, event):
        self.query_one("#peer-table", DataTable).focus()
        self.adapt_columns(self.size.width)

    @on(DataTable.RowHighlighted, "#peer-table")
    def highlighted(self, event):
        self.show_detail()

    @on(DataTable.RowSelected, "#peer-table")
    def inspect_row(self, event):
        event.stop()
        row = self.inventory.get(event.row_key.value)
        if row:
            self.app.push_screen(InventoryDetails(" · ".join(map(str, row["cells"])) + " · " + row["detail"]))

    def show_detail(self):
        table = self.query_one("#peer-table", DataTable)
        detail = "No matching rows · F6 scope · Ctrl+F search"
        if table.row_count and 0 <= table.cursor_row < table.row_count:
            key = table.ordered_rows[table.cursor_row].key.value
            detail = self.inventory.get(key, {}).get("detail", detail)
        self.query_one("#agent-detail", Static).update(clean(detail, 1000))

    def adapt_columns(self, width):
        table = self.query_one("#peer-table", DataTable)
        pane_fill = getattr(self.app, "pane_fill", False)
        compact_rows = pane_fill or width < 40
        mode_changed = compact_rows != self.compact_rows
        self.compact_rows = compact_rows
        if pane_fill:
            self.styles.padding = 0
            for selector in ("relay-count", "worker-count", "inventory-scopes", "agent-search",
                             "agent-detail", "receipt", "agent-error"):
                self.query_one("#" + selector).display = False
        if table.columns:
            available = max(1, width - self.styles.padding.width - 1)
            padding = 0 if compact_rows else 1
            widths = ((max(1, available - _design.width("●MR") - _design.width("AGY")), _design.width("●MR"), _design.width("AGY")) if compact_rows else
                      (max(8, available - 22), 8, 8))
            columns = list(table.columns.values())
            if table.cell_padding != padding or any(c.width != w for c, w in zip(columns, widths)):
                # Resize without disturbing an independently scrolled inventory.
                table.set_reactive(DataTable.cell_padding, padding)
                for column, target in zip(columns, widths):
                    column.width = target
                table.virtual_size = Size(sum(widths) + 2 * padding * len(columns), table.virtual_size.height)
                table._clear_caches()
                table.refresh(layout=True)
        if pane_fill:
            set_table_header(table, False)
        elif getattr(self.app, "desktop_panel", False):
            height = self.size.height
            self.query_one("#relay-count").display = height >= 8
            self.query_one("#worker-count").display = height >= 10
            self.query_one("#inventory-scopes").display = height >= 3
            search = self.query_one("#agent-search", Input)
            search.display = height >= 4 or search.has_focus
            self.query_one("#agent-detail").display = height >= 14
            self.query_one("#receipt").display = height >= 16
            self.query_one("#agent-error").display = height >= 6
            set_table_header(table, height >= 5 and not compact_rows)
        else:
            set_table_header(table, not compact_rows)
            self.query_one("#receipt").display = self.size.height >= 12
            self.query_one("#agent-detail").display = self.size.height >= 8
        return mode_changed

    def on_resize(self, event):
        if self.is_mounted:
            if self.adapt_columns(event.size.width):
                self.render_rows()
            if self.snapshot:
                self.render_counts(event.size.width)
                self.call_after_refresh(self.render_counts)


class SystemSummary(Vertical):
    """Fixed tables reuse MiOS Monitor's existing hardware/service collectors."""
    DEFAULT_CSS = _theme_css("""
    SystemSummary { height: 1fr; padding: 0 1; overflow-y: auto; overflow-x: hidden; scrollbar-size-vertical: 1;
        scrollbar-size-horizontal: 0; scrollbar-background: transparent; scrollbar-color: @MIOS:accent@; background: transparent; }
    #metric-table, #summary-services { height: auto; min-height: 2; }
    #system-status { height: 1; color: @MIOS:warning@; }
    """ + _SHARED_TABLE_CSS)

    def __init__(self, telemetry, services, managed=False, **kwargs):
        super().__init__(**kwargs)
        self.telemetry, self.services = telemetry, services
        self.refreshing = False
        self.managed = managed

    def compose(self):
        yield DataTable(id="metric-table", cursor_type="row", zebra_stripes=True, show_row_labels=False)
        yield DataTable(id="summary-services", cursor_type="row", zebra_stripes=True, show_row_labels=False)
        yield Static("", id="system-status", markup=False)

    def on_mount(self):
        self.query_one("#metric-table", DataTable).add_columns("Resource", "Use")
        self.query_one("#summary-services", DataTable).add_columns("Service", "State")
        if not self.managed:
            self.set_interval(3, self.schedule_refresh)
            self.call_after_refresh(self.schedule_refresh)

    def render_snapshot(self, telemetry, services):
        cpu, ram, disk, _, load = telemetry
        sync_rows(self.query_one("#metric-table", DataTable), [
            ("cpu", ("CPU", f"{cpu:.0f}%")), ("ram", ("Memory", f"{ram:.0f}%")),
            ("disk", ("Disk", f"{disk:.0f}%")), ("load", ("Load", load))])
        sync_rows(self.query_one("#summary-services", DataTable), [
            (name, (name, "Up" if up else "Down")) for name, _, up in services])
        for table in self.query(DataTable):
            # Textual's inherited 100% cap clips this scroll view; a numeric content cap keeps all rows available.
            content_height = sum(row.height for row in table.ordered_rows)
            if table.show_header:
                content_height += table.header_height
            table.styles.max_height = max(2, content_height)
        self.query_one("#system-status", Static).update("")

    def schedule_refresh(self):
        if not self.refreshing:
            self.run_worker(self.refresh_snapshot(), group="snapshot", exit_on_error=False)

    async def refresh_snapshot(self):
        if self.refreshing or not self.is_on_screen:
            return
        self.refreshing = True
        try:
            telemetry = await asyncio.to_thread(self.telemetry)
            services = await asyncio.to_thread(self.services)
            self.render_snapshot(telemetry, services)
        except Exception as exc:
            self.query_one("#system-status", Static).update(f"Collector: {clean(exc, 60)}")
        finally:
            self.refreshing = False
