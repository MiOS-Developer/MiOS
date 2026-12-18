// AI-hint: Tier-1 Wasm sandbox runtime on wasmtime: fuel-bounded, 64 MiB memory cap, and a guest surface limited to the mios_sys_* host imports (task_3251).
// AI-related: src/mios-rs/mios-node/src/exec.rs, src/mios-rs/mios-node/src/device.rs, usr/libexec/mios/node/wasm_sandbox.py, usr/share/doc/mios/adr/0020-edge-mesh-binary-wire-protocol-and-dual-tier-sandboxing.md
//! MiOS Tier-1 WebAssembly sandbox runtime.
//!
//! A guest module is compiled and run by `wasmtime` with three hard bounds:
//!
//! * **Fuel.** Every run starts with a fixed fuel budget. Wasm instructions and
//!   host calls both draw from it, and a guest that runs dry is terminated.
//! * **Memory.** Linear memory can never exceed [`MEMORY_CAP_BYTES`] (64 MiB).
//!   A task may ask for less, never for more.
//! * **Host surface.** The only imports a guest may declare are the
//!   `mios_sys_*` functions of module [`HOST_MODULE`]. There is no WASI, no
//!   filesystem, no network and no wall clock. A module importing anything
//!   else is rejected before it runs.
//!
//! Runs are deterministic: the same module, input, limits and hardware state
//! give the same [`WasmOutcome`], including the fuel consumed. Threads are not
//! compiled in, NaN payloads are canonicalised, and `mios_sys_time` is a
//! logical clock (fuel consumed so far), not the host clock.
//!
//! # Guest ABI
//!
//! The guest exports `memory` and an entry point: `mios_main() -> i32`, whose
//! return value is the exit code, or `_start()`, which exits 0 on return.
//! Pointers and lengths are `i32` offsets into the exported memory. A call
//! returns a non-negative value on success and a negative
//! [`HardwareErrorCode`] value on failure.
//!
//! | Import | Result |
//! |---|---|
//! | `mios_sys_input_len() -> i32` | length of the task input |
//! | `mios_sys_read(offset, ptr, len) -> i32` | bytes of input copied to `ptr` |
//! | `mios_sys_write(ptr, len) -> i32` | bytes appended to the task output |
//! | `mios_sys_log(ptr, len) -> i32` | bytes appended to the task log |
//! | `mios_sys_time() -> i64` | logical clock: fuel consumed so far |
//! | `mios_sys_exit(code)` | ends the run with `code`; does not return |
//! | `mios_sys_gpio_read(pin) -> i32` | pin level 0 or 1 |
//! | `mios_sys_gpio_write(pin, value) -> i32` | 0 |
//! | `mios_sys_i2c_transfer(bus, addr, wptr, wlen, rptr, rlen) -> i32` | bytes read into `rptr` |
//!
//! The hardware imports go through [`SandboxedHardwareController`], so the
//! node's GPIO and I2C allowlist applies to every guest call.

use crate::hardware::{HardwareErrorCode, SandboxedHardwareController};
use std::ops::Range;
use std::sync::Arc;
use wasmtime::{
    Caller, Config, Engine, Extern, ExternType, Linker, Memory, Module, ResourceLimiter, Store,
    Trap,
};

/// Import module that carries the host surface.
pub const HOST_MODULE: &str = "env";
/// Every permitted import name starts with this prefix.
pub const IMPORT_PREFIX: &str = "mios_sys_";
/// Hard ceiling on guest linear memory. No limit a caller passes can raise it.
pub const MEMORY_CAP_BYTES: usize = 64 * 1024 * 1024;
/// Fuel budget of one run unless the caller sets another.
/// Parity twin: usr/libexec/mios/node/wasm_sandbox.py (WasmExecutionConfig.max_fuel)
pub const DEFAULT_FUEL: u64 = 1_000_000;
/// Largest module accepted for compilation (the wire protocol's largest payload class).
pub const MAX_MODULE_BYTES: usize = 1024 * 1024;
/// Largest task output a guest may accumulate through `mios_sys_write`.
pub const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
/// Largest total log text a guest may accumulate through `mios_sys_log`.
pub const MAX_LOG_BYTES: usize = 64 * 1024;
/// Largest table (in elements) a guest may hold.
pub const MAX_TABLE_ELEMENTS: usize = 65_536;

/// Fuel charged for entering any host import.
const HOST_CALL_FUEL: u64 = 16;
/// Guest bytes a host import moves per unit of fuel.
const HOST_BYTES_PER_FUEL: u64 = 8;

/// Exit code of a run that exhausted its fuel.
/// Parity twin: usr/libexec/mios/node/wasm_sandbox.py (exit_code 124)
pub const EXIT_FUEL_EXHAUSTED: i32 = 124;
/// Exit code of a run stopped by the memory cap.
/// Parity twin: usr/libexec/mios/node/wasm_sandbox.py (exit_code 137)
pub const EXIT_MEMORY_LIMIT: i32 = 137;
/// Exit code of a guest that trapped.
pub const EXIT_TRAP: i32 = 134;
/// Exit code of a module the sandbox refused to run.
pub const EXIT_INVALID_MODULE: i32 = 126;

/// Resource limits of one sandboxed run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WasmLimits {
    max_memory_bytes: usize,
    max_fuel: u64,
}

impl WasmLimits {
    /// Limits with `max_memory_bytes` clamped to [`MEMORY_CAP_BYTES`].
    /// A request of 0 bytes means "the cap".
    pub fn new(max_memory_bytes: usize, max_fuel: u64) -> Self {
        let max_memory_bytes = if max_memory_bytes == 0 {
            MEMORY_CAP_BYTES
        } else {
            max_memory_bytes.min(MEMORY_CAP_BYTES)
        };
        Self {
            max_memory_bytes,
            max_fuel,
        }
    }

    pub fn max_memory_bytes(&self) -> usize {
        self.max_memory_bytes
    }

    pub fn max_fuel(&self) -> u64 {
        self.max_fuel
    }
}

impl Default for WasmLimits {
    fn default() -> Self {
        Self::new(MEMORY_CAP_BYTES, DEFAULT_FUEL)
    }
}

/// Why a run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Termination {
    /// The entry point returned.
    Completed,
    /// The guest called `mios_sys_exit`.
    Exited,
    /// The fuel budget ran out.
    FuelExhausted,
    /// The guest needed more linear memory than its limit allows.
    MemoryLimit,
    /// The guest trapped (unreachable, out-of-bounds access, stack overflow, ...).
    Trap,
    /// The module was refused: malformed, oversized, a forbidden import, or no entry point.
    InvalidModule,
}

/// Structured result of one sandboxed run.
/// Parity twin: usr/libexec/mios/node/wasm_sandbox.py (ExecutionResult)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmOutcome {
    /// True only when the guest ran to an exit code of 0.
    pub success: bool,
    pub exit_code: i32,
    pub termination: Termination,
    pub fuel_consumed: u64,
    /// Peak size of guest linear memory.
    pub memory_used_bytes: usize,
    /// Bytes the guest wrote with `mios_sys_write`. Empty unless the guest
    /// reached its own exit, so a terminated run never yields a partial result.
    pub output_data: Vec<u8>,
    pub logs: Vec<String>,
    pub error_msg: Option<String>,
}

/// Enforces the memory limit and records peak use.
struct MemoryGuard {
    limit: usize,
    peak: usize,
    denied: bool,
}

impl ResourceLimiter for MemoryGuard {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        if desired > self.limit {
            self.denied = true;
            return Ok(false);
        }
        self.peak = self.peak.max(desired);
        Ok(true)
    }

    fn table_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(desired <= MAX_TABLE_ELEMENTS)
    }

    fn instances(&self) -> usize {
        1
    }

    fn tables(&self) -> usize {
        4
    }

    fn memories(&self) -> usize {
        1
    }
}

/// Per-run host state behind the `mios_sys_*` imports.
struct HostState {
    input: Vec<u8>,
    output: Vec<u8>,
    logs: Vec<String>,
    log_bytes: usize,
    exit_code: Option<i32>,
    fuel_budget: u64,
    hardware: Arc<SandboxedHardwareController>,
    memory: MemoryGuard,
}

const ERR_INVALID: i32 = HardwareErrorCode::InvalidParameter as i32;

/// Draws the cost of a host call that moves `bytes` guest bytes from the fuel
/// budget, so host-side work is bounded by the same budget as guest code.
fn charge(caller: &mut Caller<'_, HostState>, bytes: usize) -> wasmtime::Result<()> {
    let cost = HOST_CALL_FUEL + bytes as u64 / HOST_BYTES_PER_FUEL;
    let fuel = caller.get_fuel()?;
    if cost > fuel {
        caller.set_fuel(0)?;
        return Err(Trap::OutOfFuel.into());
    }
    caller.set_fuel(fuel - cost)
}

fn guest_memory(caller: &mut Caller<'_, HostState>) -> wasmtime::Result<Memory> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Ok(memory),
        _ => Err(wasmtime::format_err!(
            "guest called a {IMPORT_PREFIX}* import without exporting `memory`"
        )),
    }
}

/// The byte range `[ptr, ptr + len)` if it lies inside a memory of `size` bytes.
fn guest_range(ptr: i32, len: i32, size: usize) -> Option<Range<usize>> {
    if ptr < 0 || len < 0 {
        return None;
    }
    let start = ptr as usize;
    let end = start.checked_add(len as usize)?;
    (end <= size).then_some(start..end)
}

fn hardware_result(result: Result<i32, HardwareErrorCode>) -> i32 {
    match result {
        Ok(value) => value,
        Err(code) => code as i32,
    }
}

fn link_host_imports(linker: &mut Linker<HostState>) -> wasmtime::Result<()> {
    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_input_len",
        |mut caller: Caller<'_, HostState>| -> wasmtime::Result<i32> {
            charge(&mut caller, 0)?;
            Ok(i32::try_from(caller.data().input.len()).unwrap_or(i32::MAX))
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_read",
        |mut caller: Caller<'_, HostState>,
         offset: i32,
         ptr: i32,
         len: i32|
         -> wasmtime::Result<i32> {
            let memory = guest_memory(&mut caller)?;
            let size = memory.data_size(&caller);
            let Some(range) = guest_range(ptr, len, size) else {
                charge(&mut caller, 0)?;
                return Ok(ERR_INVALID);
            };
            let available = match usize::try_from(offset) {
                Ok(offset) => caller.data().input.len().saturating_sub(offset),
                Err(_) => {
                    charge(&mut caller, 0)?;
                    return Ok(ERR_INVALID);
                }
            };
            let count = range.len().min(available);
            charge(&mut caller, count)?;
            let (data, state) = memory.data_and_store_mut(&mut caller);
            let offset = offset as usize;
            data[range.start..range.start + count]
                .copy_from_slice(&state.input[offset..offset + count]);
            Ok(count as i32)
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_write",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
            let memory = guest_memory(&mut caller)?;
            let size = memory.data_size(&caller);
            let Some(range) = guest_range(ptr, len, size) else {
                charge(&mut caller, 0)?;
                return Ok(ERR_INVALID);
            };
            charge(&mut caller, range.len())?;
            let (data, state) = memory.data_and_store_mut(&mut caller);
            if state.output.len() + range.len() > MAX_OUTPUT_BYTES {
                return Ok(ERR_INVALID);
            }
            let count = range.len();
            state.output.extend_from_slice(&data[range]);
            Ok(count as i32)
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_log",
        |mut caller: Caller<'_, HostState>, ptr: i32, len: i32| -> wasmtime::Result<i32> {
            let memory = guest_memory(&mut caller)?;
            let size = memory.data_size(&caller);
            let Some(range) = guest_range(ptr, len, size) else {
                charge(&mut caller, 0)?;
                return Ok(ERR_INVALID);
            };
            charge(&mut caller, range.len())?;
            let (data, state) = memory.data_and_store_mut(&mut caller);
            if state.log_bytes + range.len() > MAX_LOG_BYTES {
                return Ok(ERR_INVALID);
            }
            let count = range.len();
            state.log_bytes += count;
            let message = String::from_utf8_lossy(&data[range]);
            state.logs.push(format!("[wasm_guest] {message}"));
            Ok(count as i32)
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_time",
        |mut caller: Caller<'_, HostState>| -> wasmtime::Result<i64> {
            charge(&mut caller, 0)?;
            let consumed = caller.data().fuel_budget - caller.get_fuel()?;
            Ok(i64::try_from(consumed).unwrap_or(i64::MAX))
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_exit",
        |mut caller: Caller<'_, HostState>, code: i32| -> wasmtime::Result<()> {
            caller.data_mut().exit_code = Some(code);
            Err(wasmtime::format_err!("guest called mios_sys_exit({code})"))
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_gpio_read",
        |mut caller: Caller<'_, HostState>, pin: i32| -> wasmtime::Result<i32> {
            charge(&mut caller, 0)?;
            let Ok(pin) = u32::try_from(pin) else {
                return Ok(ERR_INVALID);
            };
            let hardware = caller.data().hardware.clone();
            Ok(hardware_result(
                hardware.mios_sys_gpio_read(pin).map(i32::from),
            ))
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_gpio_write",
        |mut caller: Caller<'_, HostState>, pin: i32, value: i32| -> wasmtime::Result<i32> {
            charge(&mut caller, 0)?;
            let (Ok(pin), Ok(value @ 0..=1)) = (u32::try_from(pin), u8::try_from(value)) else {
                return Ok(ERR_INVALID);
            };
            let hardware = caller.data().hardware.clone();
            Ok(hardware_result(
                hardware.mios_sys_gpio_write(pin, value).map(|()| 0),
            ))
        },
    )?;

    linker.func_wrap(
        HOST_MODULE,
        "mios_sys_i2c_transfer",
        |mut caller: Caller<'_, HostState>,
         bus: i32,
         addr: i32,
         write_ptr: i32,
         write_len: i32,
         read_ptr: i32,
         read_len: i32|
         -> wasmtime::Result<i32> {
            let memory = guest_memory(&mut caller)?;
            let size = memory.data_size(&caller);
            let hardware = caller.data().hardware.clone();
            let max_len = hardware.get_allowlist().max_i2c_transfer_len;
            let ranges = (
                guest_range(write_ptr, write_len, size),
                guest_range(read_ptr, read_len, size),
            );
            let (Ok(bus), Ok(addr), (Some(write_range), Some(read_range))) =
                (u8::try_from(bus), u16::try_from(addr), ranges)
            else {
                charge(&mut caller, 0)?;
                return Ok(ERR_INVALID);
            };
            if write_range.len() > max_len || read_range.len() > max_len {
                charge(&mut caller, 0)?;
                return Ok(ERR_INVALID);
            }
            charge(&mut caller, write_range.len() + read_range.len())?;
            let write_buf = memory.data(&caller)[write_range].to_vec();
            let mut read_buf = vec![0u8; read_range.len()];
            match hardware.mios_sys_i2c_transfer(bus, addr, &write_buf, &mut read_buf) {
                Ok(count) => {
                    let count = count.min(read_buf.len());
                    memory.data_mut(&mut caller)[read_range.start..read_range.start + count]
                        .copy_from_slice(&read_buf[..count]);
                    Ok(count as i32)
                }
                Err(code) => Ok(code as i32),
            }
        },
    )?;

    Ok(())
}

/// Tier-1 sandbox: compiles and runs guest modules under [`WasmLimits`].
pub struct WasmSandbox {
    engine: Engine,
    linker: Linker<HostState>,
    hardware: Arc<SandboxedHardwareController>,
}

impl WasmSandbox {
    /// Builds the engine and the `mios_sys_*` host surface. Fails only when
    /// the host cannot run the compiler backend at all.
    pub fn new(hardware: Arc<SandboxedHardwareController>) -> Result<Self, String> {
        let mut config = Config::new();
        config.consume_fuel(true);
        config.cranelift_nan_canonicalization(true);
        config.wasm_relaxed_simd(false);
        // Reserve address space for the cap, not the 4 GiB default: an edge
        // node cannot be assumed to have that much to hand out per task.
        config.memory_reservation(MEMORY_CAP_BYTES as u64);
        config.memory_reservation_for_growth(0);

        let engine = Engine::new(&config).map_err(|err| format!("wasm engine: {err}"))?;
        let mut linker = Linker::new(&engine);
        link_host_imports(&mut linker).map_err(|err| format!("wasm host imports: {err}"))?;
        Ok(Self {
            engine,
            linker,
            hardware,
        })
    }

    /// Runs `code` (a binary WebAssembly module) against `input`.
    ///
    /// Never panics on guest behaviour and never returns a host error: every
    /// way a run can end is a [`WasmOutcome`].
    pub fn execute(&self, code: &[u8], input: &[u8], limits: WasmLimits) -> WasmOutcome {
        if code.is_empty() {
            return refused("Empty Wasm bytecode payload".to_string());
        }
        if code.len() > MAX_MODULE_BYTES {
            return refused(format!(
                "Wasm module is {} bytes; the limit is {MAX_MODULE_BYTES}",
                code.len()
            ));
        }
        let module = match Module::from_binary(&self.engine, code) {
            Ok(module) => module,
            Err(err) => return refused(format!("Invalid Wasm module: {err}")),
        };
        for import in module.imports() {
            let scoped = import.module() == HOST_MODULE
                && import.name().starts_with(IMPORT_PREFIX)
                && matches!(import.ty(), ExternType::Func(_));
            if !scoped {
                return refused(format!(
                    "Import `{}.{}` is outside the {HOST_MODULE}.{IMPORT_PREFIX}* host surface",
                    import.module(),
                    import.name()
                ));
            }
        }

        let state = HostState {
            input: input.to_vec(),
            output: Vec::new(),
            logs: Vec::new(),
            log_bytes: 0,
            exit_code: None,
            fuel_budget: limits.max_fuel,
            hardware: self.hardware.clone(),
            memory: MemoryGuard {
                limit: limits.max_memory_bytes,
                peak: 0,
                denied: false,
            },
        };
        let mut store = Store::new(&self.engine, state);
        store.limiter(|state| &mut state.memory);
        if let Err(err) = store.set_fuel(limits.max_fuel) {
            return refused(format!("wasm fuel: {err}"));
        }

        // Instantiation runs data/element initialisers and any start function,
        // so it is bounded and classified exactly like the entry call.
        let run = self
            .linker
            .instantiate(&mut store, &module)
            .map_err(|err| (err, true))
            .and_then(|instance| {
                if let Ok(main) = instance.get_typed_func::<(), i32>(&mut store, "mios_main") {
                    main.call(&mut store, ()).map_err(|err| (err, false))
                } else if let Ok(start) = instance.get_typed_func::<(), ()>(&mut store, "_start") {
                    start
                        .call(&mut store, ())
                        .map(|()| 0)
                        .map_err(|err| (err, false))
                } else {
                    Err((
                        wasmtime::format_err!(
                            "module exports neither `mios_main() -> i32` nor `_start()`"
                        ),
                        true,
                    ))
                }
            });

        let fuel_consumed = limits
            .max_fuel
            .saturating_sub(store.get_fuel().unwrap_or(0));
        let state = store.into_data();
        let memory_used_bytes = state.memory.peak;

        let (termination, exit_code, error_msg) = match run {
            Ok(code) => (Termination::Completed, code, None),
            Err((err, before_entry)) => {
                if let Some(code) = state.exit_code {
                    (Termination::Exited, code, None)
                } else if err.downcast_ref::<Trap>() == Some(&Trap::OutOfFuel) {
                    (
                        Termination::FuelExhausted,
                        EXIT_FUEL_EXHAUSTED,
                        Some(format!("Fuel limit exhausted: budget {}", limits.max_fuel)),
                    )
                } else if state.memory.denied {
                    (
                        Termination::MemoryLimit,
                        EXIT_MEMORY_LIMIT,
                        Some(format!(
                            "Memory limit exceeded: guest needs more than {} bytes",
                            limits.max_memory_bytes
                        )),
                    )
                } else if let Some(trap) = err.downcast_ref::<Trap>() {
                    (
                        Termination::Trap,
                        EXIT_TRAP,
                        Some(format!("Wasm trap: {trap}")),
                    )
                } else if before_entry {
                    (
                        Termination::InvalidModule,
                        EXIT_INVALID_MODULE,
                        Some(format!("Wasm module refused: {err}")),
                    )
                } else {
                    (
                        Termination::Trap,
                        EXIT_TRAP,
                        Some(format!("Wasm host call failed: {err}")),
                    )
                }
            }
        };

        let reached_exit = matches!(termination, Termination::Completed | Termination::Exited);
        let success = reached_exit && exit_code == 0;
        WasmOutcome {
            success,
            exit_code,
            termination,
            fuel_consumed,
            memory_used_bytes,
            output_data: if reached_exit {
                state.output
            } else {
                Vec::new()
            },
            logs: state.logs,
            error_msg: error_msg
                .or_else(|| (!success).then(|| format!("Wasm guest exited with code {exit_code}"))),
        }
    }
}

fn refused(error_msg: String) -> WasmOutcome {
    WasmOutcome {
        success: false,
        exit_code: EXIT_INVALID_MODULE,
        termination: Termination::InvalidModule,
        fuel_consumed: 0,
        memory_used_bytes: 0,
        output_data: Vec::new(),
        logs: Vec::new(),
        error_msg: Some(error_msg),
    }
}

/// A complete guest module that copies its input to its output: the built-in
/// module of the standalone demo. It is the binary form of [`ECHO_MODULE_WAT`];
/// a unit test keeps the two identical.
pub const ECHO_MODULE: &[u8] = &[
    0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x12, 0x03, 0x60, 0x00, 0x01, 0x7f, 0x60,
    0x03, 0x7f, 0x7f, 0x7f, 0x01, 0x7f, 0x60, 0x02, 0x7f, 0x7f, 0x01, 0x7f, 0x02, 0x43, 0x03, 0x03,
    0x65, 0x6e, 0x76, 0x12, 0x6d, 0x69, 0x6f, 0x73, 0x5f, 0x73, 0x79, 0x73, 0x5f, 0x69, 0x6e, 0x70,
    0x75, 0x74, 0x5f, 0x6c, 0x65, 0x6e, 0x00, 0x00, 0x03, 0x65, 0x6e, 0x76, 0x0d, 0x6d, 0x69, 0x6f,
    0x73, 0x5f, 0x73, 0x79, 0x73, 0x5f, 0x72, 0x65, 0x61, 0x64, 0x00, 0x01, 0x03, 0x65, 0x6e, 0x76,
    0x0e, 0x6d, 0x69, 0x6f, 0x73, 0x5f, 0x73, 0x79, 0x73, 0x5f, 0x77, 0x72, 0x69, 0x74, 0x65, 0x00,
    0x02, 0x03, 0x02, 0x01, 0x00, 0x05, 0x03, 0x01, 0x00, 0x01, 0x07, 0x16, 0x02, 0x06, 0x6d, 0x65,
    0x6d, 0x6f, 0x72, 0x79, 0x02, 0x00, 0x09, 0x6d, 0x69, 0x6f, 0x73, 0x5f, 0x6d, 0x61, 0x69, 0x6e,
    0x00, 0x03, 0x0a, 0x19, 0x01, 0x17, 0x01, 0x01, 0x7f, 0x41, 0x00, 0x41, 0x00, 0x10, 0x00, 0x10,
    0x01, 0x21, 0x00, 0x41, 0x00, 0x20, 0x00, 0x10, 0x02, 0x1a, 0x41, 0x00, 0x0b,
];

/// Text form of [`ECHO_MODULE`].
pub const ECHO_MODULE_WAT: &str = r#"(module
  (import "env" "mios_sys_input_len" (func (result i32)))
  (import "env" "mios_sys_read" (func (param i32 i32 i32) (result i32)))
  (import "env" "mios_sys_write" (func (param i32 i32) (result i32)))
  (memory (export "memory") 1)
  (func (export "mios_main") (result i32)
    (local i32)
    (local.set 0 (call 1 (i32.const 0) (i32.const 0) (call 0)))
    (drop (call 2 (i32.const 0) (local.get 0)))
    (i32.const 0)))
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hardware::HardwareAllowlist;

    fn sandbox() -> WasmSandbox {
        let (hardware, _) = SandboxedHardwareController::new_mock(HardwareAllowlist::default());
        WasmSandbox::new(Arc::new(hardware)).expect("engine")
    }

    fn wasm(text: &str) -> Vec<u8> {
        wat::parse_str(text).expect("valid wat")
    }

    /// Counts to `iterations` in a loop, then returns 0.
    fn counting_module(iterations: u32) -> Vec<u8> {
        wasm(&format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "mios_main") (result i32)
                (local $i i32)
                (loop $again
                  (local.set $i (i32.add (local.get $i) (i32.const 1)))
                  (br_if $again (i32.lt_u (local.get $i) (i32.const {iterations}))))
                (i32.const 0)))"#
        ))
    }

    #[test]
    fn echo_module_binary_matches_its_text() {
        assert_eq!(ECHO_MODULE, wasm(ECHO_MODULE_WAT).as_slice());
    }

    #[test]
    fn guest_returns_structured_result() {
        let outcome = sandbox().execute(ECHO_MODULE, b"temperature=22.4", WasmLimits::default());
        assert!(outcome.success, "{:?}", outcome.error_msg);
        assert_eq!(outcome.termination, Termination::Completed);
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.output_data, b"temperature=22.4");
        assert_eq!(outcome.error_msg, None);
        assert!(outcome.fuel_consumed > 0 && outcome.fuel_consumed < DEFAULT_FUEL);
        assert_eq!(outcome.memory_used_bytes, 65_536);
    }

    #[test]
    fn identical_runs_are_identical() {
        let sandbox = sandbox();
        let first = sandbox.execute(&counting_module(5_000), b"x", WasmLimits::default());
        let second = sandbox.execute(&counting_module(5_000), b"x", WasmLimits::default());
        assert!(first.success);
        assert_eq!(first, second);
        // A separately built engine agrees too, fuel included.
        let third = self::sandbox().execute(&counting_module(5_000), b"x", WasmLimits::default());
        assert_eq!(first, third);
        // The fuel count tracks the work done; it is not a constant.
        let longer = sandbox.execute(&counting_module(10_000), b"x", WasmLimits::default());
        assert!(longer.fuel_consumed > first.fuel_consumed);
    }

    #[test]
    fn fuel_budget_decides_whether_a_bounded_loop_finishes() {
        let sandbox = sandbox();
        let module = counting_module(5_000);

        let starved = sandbox.execute(&module, b"", WasmLimits::new(0, 1_000));
        assert!(!starved.success);
        assert_eq!(starved.termination, Termination::FuelExhausted);
        assert_eq!(starved.exit_code, EXIT_FUEL_EXHAUSTED);

        // Control: the same module finishes once the budget covers it.
        let funded = sandbox.execute(&module, b"", WasmLimits::new(0, DEFAULT_FUEL));
        assert!(funded.success, "{:?}", funded.error_msg);
        assert_eq!(funded.termination, Termination::Completed);
    }

    #[test]
    fn infinite_loop_is_terminated_without_a_partial_result() {
        let module = wasm(
            r#"(module
              (import "env" "mios_sys_write" (func $write (param i32 i32) (result i32)))
              (memory (export "memory") 1)
              (data (i32.const 0) "partial")
              (func (export "mios_main") (result i32)
                (drop (call $write (i32.const 0) (i32.const 7)))
                (loop $forever (br $forever))
                (i32.const 0)))"#,
        );
        let outcome = sandbox().execute(&module, b"", WasmLimits::default());
        assert!(!outcome.success);
        assert_eq!(outcome.termination, Termination::FuelExhausted);
        assert_eq!(outcome.fuel_consumed, DEFAULT_FUEL);
        assert!(outcome.output_data.is_empty());
    }

    #[test]
    fn host_calls_draw_on_the_fuel_budget() {
        // 100 000 reads of a 4 KiB input cost far more than the loop around them.
        let module = wasm(
            r#"(module
              (import "env" "mios_sys_read" (func $read (param i32 i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "mios_main") (result i32)
                (local $i i32)
                (loop $again
                  (drop (call $read (i32.const 0) (i32.const 0) (i32.const 4096)))
                  (local.set $i (i32.add (local.get $i) (i32.const 1)))
                  (br_if $again (i32.lt_u (local.get $i) (i32.const 100000))))
                (i32.const 0)))"#,
        );
        let outcome = sandbox().execute(&module, &[7u8; 4096], WasmLimits::default());
        assert_eq!(outcome.termination, Termination::FuelExhausted);
    }

    /// Grows memory by `pages` and traps if the grow is refused.
    fn growing_module(pages: u32) -> Vec<u8> {
        wasm(&format!(
            r#"(module
              (memory (export "memory") 1)
              (func (export "mios_main") (result i32)
                (if (i32.eq (memory.grow (i32.const {pages})) (i32.const -1))
                  (then unreachable))
                (i32.const 0)))"#
        ))
    }

    #[test]
    fn memory_growth_is_capped_at_64_mib() {
        let sandbox = sandbox();

        // 1 + 1023 pages is exactly 64 MiB: allowed.
        let at_cap = sandbox.execute(&growing_module(1023), b"", WasmLimits::default());
        assert!(at_cap.success, "{:?}", at_cap.error_msg);
        assert_eq!(at_cap.memory_used_bytes, MEMORY_CAP_BYTES);

        // One page more is refused.
        let over_cap = sandbox.execute(&growing_module(1024), b"", WasmLimits::default());
        assert!(!over_cap.success);
        assert_eq!(over_cap.termination, Termination::MemoryLimit);
        assert_eq!(over_cap.exit_code, EXIT_MEMORY_LIMIT);
        assert_eq!(over_cap.memory_used_bytes, 65_536);
    }

    #[test]
    fn caller_cannot_raise_the_memory_cap() {
        let limits = WasmLimits::new(1 << 30, DEFAULT_FUEL);
        assert_eq!(limits.max_memory_bytes(), MEMORY_CAP_BYTES);
        let outcome = sandbox().execute(&growing_module(1024), b"", limits);
        assert_eq!(outcome.termination, Termination::MemoryLimit);
    }

    #[test]
    fn task_may_lower_the_memory_limit() {
        let sandbox = sandbox();
        let limits = WasmLimits::new(1024 * 1024, DEFAULT_FUEL);
        assert!(sandbox.execute(&growing_module(15), b"", limits).success);
        let outcome = sandbox.execute(&growing_module(16), b"", limits);
        assert_eq!(outcome.termination, Termination::MemoryLimit);
    }

    #[test]
    fn oversized_initial_memory_is_refused() {
        let module = wasm(
            r#"(module
              (memory (export "memory") 1025)
              (func (export "mios_main") (result i32) (i32.const 0)))"#,
        );
        let outcome = sandbox().execute(&module, b"", WasmLimits::default());
        assert!(!outcome.success);
        assert_eq!(outcome.termination, Termination::MemoryLimit);
    }

    #[test]
    fn imports_outside_the_host_surface_are_refused() {
        let sandbox = sandbox();
        for import in [
            r#"(import "wasi_snapshot_preview1" "fd_write" (func (param i32 i32 i32 i32) (result i32)))"#,
            r#"(import "env" "open" (func (param i32) (result i32)))"#,
            r#"(import "env" "mios_sys_bogus" (func (result i32)))"#,
            r#"(import "env" "mios_sys_gpio_read" (func (param i64) (result i32)))"#,
            r#"(import "env" "mios_sys_memory" (memory 1))"#,
        ] {
            let module = wasm(&format!(
                r#"(module {import}
                  (func (export "mios_main") (result i32) (i32.const 0)))"#
            ));
            let outcome = sandbox.execute(&module, b"", WasmLimits::default());
            assert!(!outcome.success, "{import}");
            assert_eq!(outcome.termination, Termination::InvalidModule, "{import}");
            assert_eq!(outcome.exit_code, EXIT_INVALID_MODULE, "{import}");
            assert_eq!(outcome.fuel_consumed, 0, "{import}");
        }
    }

    #[test]
    fn malformed_modules_are_refused() {
        let sandbox = sandbox();
        for code in [&b""[..], b"WASM_BYTECODE", b"\0asm\x01\0\0\0\xff\xff"] {
            let outcome = sandbox.execute(code, b"", WasmLimits::default());
            assert_eq!(outcome.termination, Termination::InvalidModule);
            assert!(outcome.error_msg.is_some());
        }
        let no_entry = wasm(r#"(module (memory (export "memory") 1))"#);
        let outcome = sandbox.execute(&no_entry, b"", WasmLimits::default());
        assert_eq!(outcome.termination, Termination::InvalidModule);

        let oversized = vec![0u8; MAX_MODULE_BYTES + 1];
        let outcome = sandbox.execute(&oversized, b"", WasmLimits::default());
        assert_eq!(outcome.termination, Termination::InvalidModule);
    }

    #[test]
    fn guest_trap_is_reported() {
        let module = wasm(
            r#"(module
              (memory (export "memory") 1)
              (func (export "mios_main") (result i32)
                (i32.load (i32.const 0x7fffffff))))"#,
        );
        let outcome = sandbox().execute(&module, b"", WasmLimits::default());
        assert!(!outcome.success);
        assert_eq!(outcome.termination, Termination::Trap);
        assert_eq!(outcome.exit_code, EXIT_TRAP);
    }

    #[test]
    fn exit_import_ends_the_run_with_its_code() {
        let module = |code: i32| {
            wasm(&format!(
                r#"(module
                  (import "env" "mios_sys_write" (func $write (param i32 i32) (result i32)))
                  (import "env" "mios_sys_exit" (func $exit (param i32)))
                  (memory (export "memory") 1)
                  (data (i32.const 0) "done")
                  (func (export "_start")
                    (drop (call $write (i32.const 0) (i32.const 4)))
                    (call $exit (i32.const {code}))
                    unreachable))"#
            ))
        };
        let sandbox = sandbox();

        let clean = sandbox.execute(&module(0), b"", WasmLimits::default());
        assert!(clean.success);
        assert_eq!(clean.termination, Termination::Exited);
        assert_eq!(clean.output_data, b"done");

        let failed = sandbox.execute(&module(7), b"", WasmLimits::default());
        assert!(!failed.success);
        assert_eq!(failed.termination, Termination::Exited);
        assert_eq!(failed.exit_code, 7);
        assert_eq!(failed.output_data, b"done");
    }

    #[test]
    fn log_and_time_imports() {
        let module = wasm(
            r#"(module
              (import "env" "mios_sys_log" (func $log (param i32 i32) (result i32)))
              (import "env" "mios_sys_time" (func $time (result i64)))
              (import "env" "mios_sys_write" (func $write (param i32 i32) (result i32)))
              (memory (export "memory") 1)
              (data (i32.const 0) "hello")
              (func (export "mios_main") (result i32)
                (drop (call $log (i32.const 0) (i32.const 5)))
                (i64.store (i32.const 16) (call $time))
                (i64.store (i32.const 24) (call $time))
                (drop (call $write (i32.const 16) (i32.const 16)))
                (i32.const 0)))"#,
        );
        let sandbox = sandbox();
        let outcome = sandbox.execute(&module, b"", WasmLimits::default());
        assert!(outcome.success, "{:?}", outcome.error_msg);
        assert_eq!(outcome.logs, vec!["[wasm_guest] hello".to_string()]);
        let first = i64::from_le_bytes(outcome.output_data[..8].try_into().unwrap());
        let second = i64::from_le_bytes(outcome.output_data[8..].try_into().unwrap());
        assert!(0 < first && first < second);
        // The clock is logical, so a second run reads the same values.
        assert_eq!(
            outcome,
            sandbox.execute(&module, b"", WasmLimits::default())
        );
    }

    #[test]
    fn out_of_range_pointers_return_an_error_code() {
        let module = wasm(
            r#"(module
              (import "env" "mios_sys_write" (func $write (param i32 i32) (result i32)))
              (memory (export "memory") 1)
              (func (export "mios_main") (result i32)
                (call $write (i32.const 65530) (i32.const 100))))"#,
        );
        let outcome = sandbox().execute(&module, b"", WasmLimits::default());
        assert_eq!(outcome.termination, Termination::Completed);
        assert_eq!(
            outcome.exit_code,
            HardwareErrorCode::InvalidParameter as i32
        );
        assert!(outcome.output_data.is_empty());
    }

    /// `mios_main` returns `mios_sys_gpio_write(pin, value)`, or the pin level
    /// read back when the write succeeded.
    fn gpio_module(pin: u32, value: u32) -> Vec<u8> {
        wasm(&format!(
            r#"(module
              (import "env" "mios_sys_gpio_write" (func $gw (param i32 i32) (result i32)))
              (import "env" "mios_sys_gpio_read" (func $gr (param i32) (result i32)))
              (func (export "mios_main") (result i32)
                (local $rc i32)
                (local.set $rc (call $gw (i32.const {pin}) (i32.const {value})))
                (if (result i32) (local.get $rc)
                  (then (local.get $rc))
                  (else (call $gr (i32.const {pin}))))))"#
        ))
    }

    #[test]
    fn gpio_imports_obey_the_hardware_allowlist() {
        let sandbox = sandbox();
        let run =
            |pin, value| sandbox.execute(&gpio_module(pin, value), b"", WasmLimits::default());

        // Allowed pin: the write lands and reads back.
        assert_eq!(run(17, 1).exit_code, 1);
        assert!(run(17, 0).success);
        // Pin outside the allowlist.
        assert_eq!(
            run(999, 1).exit_code,
            HardwareErrorCode::PermissionDenied as i32
        );
        // Read-only pin.
        assert_eq!(run(4, 1).exit_code, HardwareErrorCode::ReadOnlyPin as i32);
        // A level that is not 0 or 1.
        assert_eq!(
            run(17, 2).exit_code,
            HardwareErrorCode::InvalidParameter as i32
        );
    }

    #[test]
    fn i2c_import_transfers_through_guest_memory() {
        let (hardware, driver) =
            SandboxedHardwareController::new_mock(HardwareAllowlist::default());
        driver.set_mock_i2c_register(1, 0x68, 0x10, 0xAB);
        driver.set_mock_i2c_register(1, 0x68, 0x11, 0xCD);
        let sandbox = WasmSandbox::new(Arc::new(hardware)).expect("engine");

        let module = |addr: u32| {
            wasm(&format!(
                r#"(module
                  (import "env" "mios_sys_i2c_transfer"
                    (func $i2c (param i32 i32 i32 i32 i32 i32) (result i32)))
                  (import "env" "mios_sys_write" (func $write (param i32 i32) (result i32)))
                  (memory (export "memory") 1)
                  (data (i32.const 0) "\10")
                  (func (export "mios_main") (result i32)
                    (local $n i32)
                    (local.set $n (call $i2c (i32.const 1) (i32.const {addr})
                      (i32.const 0) (i32.const 1) (i32.const 8) (i32.const 2)))
                    (if (i32.lt_s (local.get $n) (i32.const 0))
                      (then (return (local.get $n))))
                    (drop (call $write (i32.const 8) (local.get $n)))
                    (i32.const 0)))"#
            ))
        };

        let allowed = sandbox.execute(&module(0x68), b"", WasmLimits::default());
        assert!(allowed.success, "{:?}", allowed.error_msg);
        assert_eq!(allowed.output_data, [0xAB, 0xCD]);

        let denied = sandbox.execute(&module(0x55), b"", WasmLimits::default());
        assert_eq!(denied.exit_code, HardwareErrorCode::PermissionDenied as i32);
    }
}
