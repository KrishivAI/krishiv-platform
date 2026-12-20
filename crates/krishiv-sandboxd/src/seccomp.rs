// SPDX-License-Identifier: Apache-2.0
// Copyright 2026 Krishiv AI
//! The system calls user code may not make.
//!
//! A list of what is refused, not of what is allowed: user code is any program of a data scientist's image, and a list
//! of allowed calls breaks with the next C library. What is refused is what reaches other processes, the kernel's
//! rarely used and often broken parts, and namespaces, with which a process gains capabilities over itself. The same
//! table holds on every backend; a container runtime's own filter comes on top.

use std::collections::BTreeMap;

use seccompiler::{
    BpfProgram, SeccompAction, SeccompCmpArgLen, SeccompCmpOp, SeccompCondition, SeccompFilter,
    SeccompRule,
};

/// Why the filters could not be applied.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    /// The table does not compile for this machine.
    #[error("{0}")]
    Backend(#[from] seccompiler::BackendError),
    /// The kernel refused it.
    #[error("{0}")]
    Apply(#[from] seccompiler::Error),
}

/// Refused whatever the arguments are.
const REFUSED: &[libc::c_long] = &[
    // Other processes.
    libc::SYS_ptrace,
    libc::SYS_process_vm_readv,
    libc::SYS_process_vm_writev,
    libc::SYS_kcmp,
    libc::SYS_pidfd_open,
    libc::SYS_pidfd_send_signal,
    libc::SYS_pidfd_getfd,
    // Work the kernel does without the checks of this filter, and programs inside the kernel.
    libc::SYS_io_uring_setup,
    libc::SYS_io_uring_enter,
    libc::SYS_io_uring_register,
    libc::SYS_bpf,
    libc::SYS_perf_event_open,
    libc::SYS_userfaultfd,
    // Mounts and namespaces.
    libc::SYS_mount,
    libc::SYS_umount2,
    libc::SYS_pivot_root,
    libc::SYS_open_tree,
    libc::SYS_move_mount,
    libc::SYS_fsopen,
    libc::SYS_fsconfig,
    libc::SYS_fsmount,
    libc::SYS_fspick,
    libc::SYS_mount_setattr,
    libc::SYS_unshare,
    libc::SYS_setns,
    // Keys, which are per user and not per sandbox.
    libc::SYS_keyctl,
    libc::SYS_add_key,
    libc::SYS_request_key,
    // The kernel itself.
    libc::SYS_kexec_load,
    libc::SYS_kexec_file_load,
    libc::SYS_init_module,
    libc::SYS_finit_module,
    libc::SYS_delete_module,
];

/// `clone` with one of these is refused.
const NAMESPACES: &[libc::c_int] = &[
    libc::CLONE_NEWNS,
    libc::CLONE_NEWCGROUP,
    libc::CLONE_NEWUTS,
    libc::CLONE_NEWIPC,
    libc::CLONE_NEWUSER,
    libc::CLONE_NEWPID,
    libc::CLONE_NEWNET,
];

/// Applies the filters to this thread and what it starts. Call it with `no_new_privs` set and no other thread.
pub(crate) fn apply(inet: bool) -> Result<(), Error> {
    for program in programs(inet)? {
        seccompiler::apply_filter(&program)?;
    }
    Ok(())
}

fn programs(inet: bool) -> Result<Vec<BpfProgram>, Error> {
    let mut programs = vec![table(inet)?, filter(clone3(), libc::ENOSYS)?];
    if cfg!(target_arch = "x86_64") {
        programs.push(x32());
    }
    Ok(programs)
}

fn filter(rules: BTreeMap<i64, Vec<SeccompRule>>, errno: i32) -> Result<BpfProgram, Error> {
    // A call of another architecture (`int 0x80`) ends the process: the filter begins with that check.
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(errno.unsigned_abs()),
        std::env::consts::ARCH.try_into()?,
    )?;
    Ok(filter.try_into()?)
}

/// `clone3` takes its flags by a pointer, which a filter cannot read. A C library that hears it does not exist uses
/// `clone`.
fn clone3() -> BTreeMap<i64, Vec<SeccompRule>> {
    BTreeMap::from([(libc::SYS_clone3, Vec::new())])
}

fn table(inet: bool) -> Result<BpfProgram, Error> {
    let mut rules: BTreeMap<i64, Vec<SeccompRule>> =
        REFUSED.iter().map(|&n| (n, Vec::new())).collect();

    // The limits of another process; a program sets its own with pid 0.
    let other = condition(0, SeccompCmpOp::Ne, 0)?;
    rules.insert(libc::SYS_prlimit64, vec![SeccompRule::new(vec![other])?]);

    // A rule matches when all its conditions do, so this one is "none of the families".
    let mut families = vec![libc::AF_UNIX, libc::AF_NETLINK];
    if inet {
        families.extend([libc::AF_INET, libc::AF_INET6]);
    }
    let none = families
        .into_iter()
        .map(|f| condition(0, SeccompCmpOp::Ne, f))
        .collect::<Result<Vec<_>, _>>()?;
    rules.insert(libc::SYS_socket, vec![SeccompRule::new(none)?]);

    let namespaces = NAMESPACES
        .iter()
        .map(|&flag| {
            let bit = u64::from(flag.unsigned_abs());
            Ok(SeccompRule::new(vec![condition(
                0,
                SeccompCmpOp::MaskedEq(bit),
                flag,
            )?])?)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    rules.insert(libc::SYS_clone, namespaces);

    filter(rules, libc::EPERM)
}

fn condition(index: u8, op: SeccompCmpOp, value: i32) -> Result<SeccompCondition, Error> {
    let value = u64::from(value.unsigned_abs());
    Ok(SeccompCondition::new(
        index,
        SeccompCmpArgLen::Dword,
        op,
        value,
    )?)
}

/// `x86_64` has a second numbering of the same calls (x32) with this bit set, which the table's numbers do not match.
fn x32() -> BpfProgram {
    const X32_BIT: u32 = 0x4000_0000;
    let op = |code: u32, jt: u8, jf: u8, k: u32| seccompiler::sock_filter {
        code: u16::try_from(code).unwrap_or_default(),
        jt,
        jf,
        k,
    };
    vec![
        op(libc::BPF_LD | libc::BPF_W | libc::BPF_ABS, 0, 0, 0), // the call's number
        op(libc::BPF_JMP | libc::BPF_JGE | libc::BPF_K, 0, 1, X32_BIT),
        op(
            libc::BPF_RET | libc::BPF_K,
            0,
            0,
            libc::SECCOMP_RET_ERRNO | libc::EPERM.unsigned_abs(),
        ),
        op(libc::BPF_RET | libc::BPF_K, 0, 0, libc::SECCOMP_RET_ALLOW),
    ]
}

#[cfg(test)]
mod tests {
    use super::programs;

    #[test]
    fn the_filters_compile() {
        for inet in [false, true] {
            assert!(programs(inet).is_ok_and(|p| p.len() >= 2));
        }
    }
}
