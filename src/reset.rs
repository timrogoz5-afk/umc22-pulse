//! The worker's last call to the host. stop() must know whether it has begun.
//!
//! No flag can tell: the worker may be preempted between setting it and the
//! call. So the claim and the call share one routine with known bounds, and
//! stop() looks at the instruction the worker is about to execute.
use crate::{asio::*, engine::*};
use std::{ffi::c_void, sync::atomic::AtomicU8};
use windows_sys::Win32::System::{Diagnostics::Debug::*, Threading::*};

/// Lets a test hold the worker between the claim and the call.
#[cfg(test)]
#[no_mangle]
pub static UMC22_TEST_HOLD: AtomicU8 = AtomicU8::new(0);
#[cfg(test)]
macro_rules! hold {
    () => {
        "2: pause\ncmp byte ptr [rip + UMC22_TEST_HOLD], 0\njne 2b"
    };
}
#[cfg(not(test))]
macro_rules! hold {
    () => {
        ""
    };
}
// if phase.compare_exchange(ENDED, RESETTING) { msg(3, 0, null, null) }
// The unwind data lets exceptions raised by the host pass through this frame.
std::arch::global_asm!(
    ".text",
    ".p2align 4",
    ".globl umc22_reset",
    ".globl umc22_reset_claimed",
    ".globl umc22_reset_called",
    ".seh_proc umc22_reset",
    "umc22_reset:",
    "sub rsp, 40",
    ".seh_stackalloc 40",
    ".seh_endprologue",
    "mov r10, rdx",
    "mov eax, {ended}",
    "mov edx, {resetting}",
    "lock cmpxchg byte ptr [rcx], dl",
    "umc22_reset_claimed:",
    "jne 3f",
    hold!(),
    "mov ecx, 3",
    "xor edx, edx",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "call r10",
    "umc22_reset_called:",
    "nop",
    "3:",
    "add rsp, 40",
    "ret",
    ".seh_endproc",
    ended = const ENDED,
    resetting = const RESETTING,
);
extern "system" {
    fn umc22_reset(phase: *const AtomicU8, msg: Message);
    static umc22_reset_claimed: c_void;
    static umc22_reset_called: c_void;
}
/// Ask the host for a reset unless stop() has already left the ENDED phase.
///
/// # Safety
/// `msg` must be callable while `phase` is ENDED.
pub unsafe fn request(phase: &AtomicU8, msg: Message) {
    umc22_reset(phase, msg);
}
/// Whether a worker seen in RESETTING has yet to enter the host. Such a worker
/// is not blocked by anything, so the caller can wait for it.
///
/// # Safety
/// `thread` must be a live handle to another thread of this process.
pub unsafe fn pending(thread: Ptr) -> bool {
    // GetThreadContext requires this alignment.
    #[repr(align(16))]
    struct Aligned(CONTEXT);
    let mut context = Aligned(std::mem::zeroed());
    context.0.ContextFlags = CONTEXT_CONTROL_AMD64;
    // The thread may hold any lock, so do nothing else while it is suspended.
    if SuspendThread(thread) == u32::MAX {
        return false;
    }
    let known = GetThreadContext(thread, &mut context.0) != 0;
    ResumeThread(thread);
    let window = &raw const umc22_reset_claimed as u64..&raw const umc22_reset_called as u64;
    known && window.contains(&context.0.Rip)
}
