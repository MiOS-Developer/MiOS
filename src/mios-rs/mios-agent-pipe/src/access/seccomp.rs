// AI-hint: Builds the classic-BPF seccomp program that the dispatch sandbox hands to bwrap, from a fixed deny floor plus configured names.
// AI-related: usr/lib/mios/agent-pipe/mios_pipe/access/seccomp.py, usr/libexec/mios/mios-seccomp-filter

use super::sandbox::strip;
use crate::py;

// linux/filter.h: BPF_LD|BPF_W|BPF_ABS, BPF_JMP|BPF_JEQ|BPF_K, BPF_JMP|BPF_JGE|BPF_K, BPF_RET|BPF_K
const LD_ABS_W: u16 = 0x20;
const JEQ_K: u16 = 0x15;
const JGE_K: u16 = 0x35;
const RET_K: u16 = 0x06;

// linux/seccomp.h
const RET_ALLOW: u32 = 0x7FFF_0000;
const RET_KILL_PROCESS: u32 = 0x8000_0000;
const RET_EPERM: u32 = 0x0005_0000 | 1;

// Offsets in struct seccomp_data.
const OFF_NR: u32 = 0;
const OFF_ARCH: u32 = 4;

const AUDIT_ARCH_X86_64: u32 = 0xC000_003E;

/// asm/unistd.h `__X32_SYSCALL_BIT`: x32 calls carry the x86_64 architecture and this bit, so the
/// compares alone would miss them.
const X32_SYSCALL_BIT: u32 = 0x4000_0000;

/// Only architectures whose numbers are verified against asm/unistd get a table.
const X86_64: &[(&str, u32)] = &[
    ("mount", 165),
    ("umount2", 166),
    ("pivot_root", 155),
    ("chroot", 161),
    ("ptrace", 101),
    ("process_vm_readv", 310),
    ("process_vm_writev", 311),
    ("kexec_load", 246),
    ("kexec_file_load", 320),
    ("init_module", 175),
    ("finit_module", 313),
    ("delete_module", 176),
    ("bpf", 321),
    ("perf_event_open", 298),
    ("add_key", 248),
    ("keyctl", 250),
    ("request_key", 249),
    ("swapon", 167),
    ("swapoff", 168),
    ("reboot", 169),
    ("settimeofday", 164),
    ("clock_settime", 227),
    ("setns", 308),
    ("userfaultfd", 323),
    ("open_by_handle_at", 304),
    ("name_to_handle_at", 303),
];

/// The floor: configuration may add names, never remove these.
const BASELINE_DENY: &[&str] = &[
    "mount",
    "umount2",
    "pivot_root",
    "chroot",
    "ptrace",
    "init_module",
    "finit_module",
    "delete_module",
    "kexec_load",
    "kexec_file_load",
    "bpf",
    "perf_event_open",
    "add_key",
    "keyctl",
    "request_key",
    "setns",
    "userfaultfd",
    "open_by_handle_at",
    "name_to_handle_at",
];

/// No safe filter can be built: unverified architecture, empty denylist or too many entries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SeccompUnsupported(pub String);

impl std::fmt::Display for SeccompUnsupported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SeccompUnsupported {}

fn unverified(machine: &str) -> SeccompUnsupported {
    SeccompUnsupported(format!(
        "no verified seccomp table for {}",
        py::repr_str(machine)
    ))
}

fn audit_arch(machine: &str) -> Result<u32, SeccompUnsupported> {
    match machine {
        "x86_64" => Ok(AUDIT_ARCH_X86_64),
        _ => Err(unverified(machine)),
    }
}

/// The verified (name, number) table of an architecture.
pub fn syscall_numbers(
    machine: &str,
) -> Result<&'static [(&'static str, u32)], SeccompUnsupported> {
    match machine {
        "x86_64" => Ok(X86_64),
        _ => Err(unverified(machine)),
    }
}

/// Sorted numbers to deny: the fixed floor plus `extra`; unknown names are dropped.
pub fn resolve_denylist(machine: &str, extra: &[String]) -> Result<Vec<u32>, SeccompUnsupported> {
    let mut numbers: Vec<u32> = syscall_numbers(machine)?
        .iter()
        .filter(|(name, _)| BASELINE_DENY.contains(name) || extra.iter().any(|e| strip(e) == *name))
        .map(|(_, number)| *number)
        .collect();
    if numbers.is_empty() {
        return Err(SeccompUnsupported(
            "denylist resolved to nothing on this architecture".to_string(),
        ));
    }
    numbers.sort_unstable();
    Ok(numbers)
}

fn insn(code: u16, jt: u8, jf: u8, k: u32) -> [u8; 8] {
    let ([c0, c1], [k0, k1, k2, k3]) = (code.to_le_bytes(), k.to_le_bytes());
    [c0, c1, jt, jf, k0, k1, k2, k3]
}

/// The sock_filter bytes; `action` "kill" kills the process, anything else returns EPERM.
pub fn build_filter(
    machine: &str,
    denied: &[u32],
    action: &str,
) -> Result<Vec<u8>, SeccompUnsupported> {
    let arch = audit_arch(machine)?;
    let deny = if strip(action).to_lowercase() == "kill" {
        RET_KILL_PROCESS
    } else {
        RET_EPERM
    };
    assemble(arch, denied, deny)
}

fn assemble(arch: u32, denied: &[u32], deny: u32) -> Result<Vec<u8>, SeccompUnsupported> {
    if denied.is_empty() {
        return Err(SeccompUnsupported(
            "refusing to build a filter that denies nothing".to_string(),
        ));
    }
    let x32 = arch == AUDIT_ARCH_X86_64;
    // From the architecture check the deny is past the load, the x32 check, every compare and the
    // allow. A jump is one byte: a longer list would wrap it and let forbidden calls through.
    let wrong_arch = u8::try_from(denied.len() + 2 + usize::from(x32)).map_err(|_| {
        SeccompUnsupported(format!(
            "{} denied syscalls exceeds the jump range",
            denied.len()
        ))
    })?;

    let mut program = vec![
        insn(LD_ABS_W, 0, 0, OFF_ARCH),
        insn(JEQ_K, 0, wrong_arch, arch),
        insn(LD_ABS_W, 0, 0, OFF_NR),
    ];
    if x32 {
        program.push(insn(JGE_K, wrong_arch - 2, 0, X32_SYSCALL_BIT));
    }
    // Every hit jumps over the remaining compares and the allow, to the deny at the end.
    program.extend(
        (1..=u8::MAX)
            .take(denied.len())
            .rev()
            .zip(denied)
            .map(|(to_deny, number)| insn(JEQ_K, to_deny, 0, *number)),
    );
    program.push(insn(RET_K, 0, 0, RET_ALLOW));
    program.push(insn(RET_K, 0, 0, deny));
    Ok(program.concat())
}

#[cfg(test)]
mod tests {
    use super::*;

    const AUDIT_ARCH_AARCH64: u32 = 0xC000_00B7;
    const FLOOR: [u32; 19] = [
        101, 155, 161, 165, 166, 175, 176, 246, 248, 249, 250, 298, 303, 304, 308, 313, 320, 321,
        323,
    ];

    /// What the kernel's interpreter would return for one call.
    fn run(program: &[u8], arch: u32, number: u32) -> u32 {
        let (mut at, mut loaded) = (0usize, 0u32);
        loop {
            let i = &program[at * 8..at * 8 + 8];
            let k = u32::from_le_bytes([i[4], i[5], i[6], i[7]]);
            at += 1;
            match u16::from_le_bytes([i[0], i[1]]) {
                LD_ABS_W => loaded = if k == OFF_ARCH { arch } else { number },
                JEQ_K => at += usize::from(if loaded == k { i[2] } else { i[3] }),
                JGE_K => at += usize::from(if loaded >= k { i[2] } else { i[3] }),
                RET_K => return k,
                other => panic!("opcode {other:#x}"),
            }
        }
    }

    #[test]
    fn the_floor_and_the_program_are_those_of_the_kernel_interface() {
        // A wrong number denies the wrong call.
        #[cfg(target_arch = "x86_64")]
        {
            #[rustfmt::skip]
            let kernel = [
                ("mount", libc::SYS_mount), ("umount2", libc::SYS_umount2), ("pivot_root", libc::SYS_pivot_root),
                ("chroot", libc::SYS_chroot), ("ptrace", libc::SYS_ptrace),
                ("process_vm_readv", libc::SYS_process_vm_readv), ("process_vm_writev", libc::SYS_process_vm_writev),
                ("kexec_load", libc::SYS_kexec_load), ("kexec_file_load", libc::SYS_kexec_file_load),
                ("init_module", libc::SYS_init_module), ("finit_module", libc::SYS_finit_module),
                ("delete_module", libc::SYS_delete_module), ("bpf", libc::SYS_bpf),
                ("perf_event_open", libc::SYS_perf_event_open), ("add_key", libc::SYS_add_key),
                ("keyctl", libc::SYS_keyctl), ("request_key", libc::SYS_request_key), ("swapon", libc::SYS_swapon),
                ("swapoff", libc::SYS_swapoff), ("reboot", libc::SYS_reboot), ("settimeofday", libc::SYS_settimeofday),
                ("clock_settime", libc::SYS_clock_settime), ("setns", libc::SYS_setns),
                ("userfaultfd", libc::SYS_userfaultfd), ("open_by_handle_at", libc::SYS_open_by_handle_at),
                ("name_to_handle_at", libc::SYS_name_to_handle_at),
            ];
            let ours = syscall_numbers("x86_64").unwrap();
            assert_eq!(
                ours.iter()
                    .map(|(name, n)| (*name, i64::from(*n)))
                    .collect::<Vec<_>>(),
                kernel
            );
        }
        let with = |added: &[u32]| {
            let mut all = [&FLOOR, added].concat();
            all.sort_unstable();
            all
        };
        for (extra, denied) in [
            (&[][..], with(&[])),
            (&["not_a_syscall"], with(&[])),
            (
                &["swapon", " reboot\u{1f}", "not_a_syscall", "", "mount"],
                with(&[167, 169]),
            ),
        ] {
            let names: Vec<String> = extra.iter().map(|name| name.to_string()).collect();
            assert_eq!(
                resolve_denylist("x86_64", &names).unwrap(),
                denied,
                "{extra:?}"
            );
        }

        let layout = |deny| {
            [
                insn(0x20, 0, 0, 4),
                insn(0x15, 0, 5, 0xC000_003E),
                insn(0x20, 0, 0, 0),
                insn(0x35, 3, 0, 0x4000_0000),
                insn(0x15, 2, 0, 101),
                insn(0x15, 1, 0, 165),
                insn(0x06, 0, 0, 0x7FFF_0000),
                insn(0x06, 0, 0, deny),
            ]
            .concat()
        };
        for (action, deny) in [
            ("errno", 0x0005_0001),
            ("bogus", 0x0005_0001),
            (" KILL\u{1c}", 0x8000_0000),
        ] {
            let program = build_filter("x86_64", &[101, 165], action).unwrap();
            assert_eq!(program, layout(deny), "{action}");
        }
        let other = assemble(AUDIT_ARCH_AARCH64, &[101, 165], RET_EPERM).unwrap();
        let mut without_x32 = layout(RET_EPERM);
        without_x32.drain(24..32);
        without_x32[11] = 4;
        without_x32[12..16].copy_from_slice(&AUDIT_ARCH_AARCH64.to_le_bytes());
        assert_eq!(other, without_x32);
    }

    #[test]
    fn only_unlisted_native_calls_pass_and_no_open_filter_is_built() {
        let build = |arch, denied: &[u32], deny| match arch {
            AUDIT_ARCH_X86_64 if deny == RET_EPERM => build_filter("x86_64", denied, "errno"),
            AUDIT_ARCH_X86_64 => build_filter("x86_64", denied, "kill"),
            _ => assemble(arch, denied, deny),
        };
        for (arch, denied, deny) in [
            (AUDIT_ARCH_X86_64, vec![100], RET_EPERM),
            (AUDIT_ARCH_X86_64, vec![100], RET_KILL_PROCESS),
            (AUDIT_ARCH_X86_64, FLOOR.to_vec(), RET_EPERM),
            (AUDIT_ARCH_X86_64, FLOOR.to_vec(), RET_KILL_PROCESS),
            // As many as a jump reaches.
            (AUDIT_ARCH_X86_64, (100..352).collect(), RET_EPERM),
            (AUDIT_ARCH_X86_64, (100..352).collect(), RET_KILL_PROCESS),
            (AUDIT_ARCH_AARCH64, (100..353).collect(), RET_EPERM),
        ] {
            let program = build(arch, &denied, deny).unwrap();
            for number in (0..400).chain([X32_SYSCALL_BIT - 1]) {
                let case = format!("{arch:#x} {} {deny:#x} {number}", denied.len());
                let listed = denied.contains(&number);
                let want = if listed { deny } else { RET_ALLOW };
                assert_eq!(run(&program, arch, number), want, "{case}");
                for other in [0x4000_0003, AUDIT_ARCH_X86_64, AUDIT_ARCH_AARCH64] {
                    if other != arch {
                        assert_eq!(run(&program, other, number), deny, "{case} {other:#x}");
                    }
                }
                if arch == AUDIT_ARCH_X86_64 {
                    let x32 = X32_SYSCALL_BIT | number;
                    assert_eq!(run(&program, arch, x32), deny, "x32 {case}");
                }
            }
            if arch == AUDIT_ARCH_X86_64 {
                let case = format!("{} {deny:#x}", denied.len());
                assert_eq!(run(&program, arch, u32::MAX), deny, "u32::MAX {case}");
            }
        }

        let unknown = SeccompUnsupported("no verified seccomp table for 'riscv64'".to_string());
        assert_eq!(resolve_denylist("riscv64", &[]), Err(unknown.clone()));
        assert_eq!(audit_arch("riscv64"), Err(unknown.clone()));
        assert_eq!(build_filter("riscv64", &[1], "errno"), Err(unknown));
        for (arch, denied) in [
            (AUDIT_ARCH_X86_64, vec![]),
            (AUDIT_ARCH_X86_64, vec![1; 253]),
            (AUDIT_ARCH_AARCH64, vec![1; 254]),
        ] {
            let built = build(arch, &denied, RET_EPERM);
            assert!(built.is_err(), "{arch:#x} {}", denied.len());
        }
    }
}
