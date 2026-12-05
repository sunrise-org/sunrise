"""Trace a fixture child on Linux x86-64. The controller supplies step-scoped syscall selectors."""
import ctypes as C
import errno
import json
import os
from pathlib import Path
import signal
import sys

LIBC = C.CDLL(None, use_errno=True)
LIBC.ptrace.argtypes = [C.c_uint, C.c_int, C.c_void_p, C.c_void_p]
LIBC.ptrace.restype = C.c_long

TRACEME = 0
GETREGS = 12
SETREGS = 13
SYSCALL = 24
SETOPTIONS = 0x4200
GET_SYSCALL_INFO = 0x420E
OPTIONS = 0x100019  # EXITKILL, TRACECLONE, TRACEEXEC, TRACESYSGOOD
WALL = 0x40000000

CALLS = {
    0: "read", 1: "write", 2: "open", 3: "close", 4: "stat", 5: "fstat", 6: "lstat",
    8: "seek", 17: "pread", 18: "pwrite", 74: "fsync", 75: "fdatasync", 77: "truncate",
    82: "rename", 87: "unlink", 257: "openat", 262: "fstatat", 263: "unlinkat",
    264: "renameat", 316: "renameat2", 332: "statx",
}
FD_CALLS = {"read", "pread", "write", "pwrite", "close", "fstat", "seek", "fsync", "fdatasync", "truncate"}


class SyscallInfo(C.Structure):
    _fields_ = [
        ("op", C.c_uint8), ("arch", C.c_uint32), ("ip", C.c_uint64),
        ("sp", C.c_uint64), ("number", C.c_uint64), ("args", C.c_uint64 * 6),
    ]


class Registers(C.Structure):
    _fields_ = [(name, C.c_uint64) for name in (
        "r15 r14 r13 r12 rbp rbx r11 r10 r9 r8 rax rcx rdx rsi rdi orig_rax rip cs "
        "eflags rsp ss fs_base gs_base ds es fs gs"
    ).split()]


def ptrace(request, tid, address=0, data=0):
    result = LIBC.ptrace(request, tid, address, data)
    if result == -1:
        error = C.get_errno()
        raise OSError(error, os.strerror(error))
    return result


def fd_path(tid, fd):
    try:
        return os.readlink(f"/proc/{tid}/fd/{fd}")
    except FileNotFoundError:
        return ""


def fd_position(tid, fd):
    with open(f"/proc/{tid}/fdinfo/{fd}") as info:
        return int(info.readline().split()[1])


def modify(tid, **changes):
    regs = Registers()
    ptrace(GETREGS, tid, data=C.byref(regs))
    for name, value in changes.items():
        setattr(regs, name, value)
    ptrace(SETREGS, tid, data=C.byref(regs))


class Trace:
    def __init__(self, leader, plan_path, log):
        self.leader = leader
        self.plan_path = plan_path
        self.log = log
        self.memory = None
        self.plan = None
        self.pending = {}
        self.ordinal = 0
        self.fired = False
        self.killed = False

    def emit(self, event):
        print(json.dumps(event), file=self.log, flush=True)

    def path(self, tid, address, fd=-100):
        name = os.fsdecode(os.pread(self.memory, 4096, address).split(b"\0", 1)[0])
        if name.startswith("/"):
            return name
        base = os.readlink(f"/proc/{tid}/cwd") if fd == -100 else fd_path(tid, fd)
        return os.path.normpath(os.path.join(base, name))

    def entry(self, tid, number, args):
        call = CALLS.get(number)
        if call is None:
            return
        signed = lambda value: C.c_int(value).value
        fd = signed(args[0])
        if call == "write" and fd == 1:
            message = os.pread(self.memory, min(args[2], 256), args[1])
            if message.startswith(b"@step "):
                self.plan = json.loads(self.plan_path.read_text())
                if message.split()[1].decode() != self.plan["step"]:
                    raise ValueError("probe and tracer disagree about the active step")
                self.ordinal = 0
                self.fired = False
            elif message.startswith(b"@result "):
                if self.plan["fault"] and not self.fired and not self.plan["fault"].get("optional"):
                    raise ValueError(f"fault missed in {self.plan['step']}")
                self.plan = None
            return
        if self.plan is None:
            return
        event = {"step": self.plan["step"], "call": call}
        if call in FD_CALLS:
            path = fd_path(tid, fd)
        elif call in {"open", "stat", "lstat", "unlink", "rename"}:
            path = self.path(tid, args[0])
            if call == "rename":
                event["destination"] = self.path(tid, args[1])
        else:
            path = self.path(tid, args[1], fd)
            if call in {"renameat", "renameat2"}:
                event["destination"] = self.path(tid, args[3], signed(args[2]))
        if not path.startswith(self.plan["directory"] + "/"):
            return
        event["file"] = Path(path).name
        if "destination" in event:
            if not event["destination"].startswith(self.plan["directory"] + "/"):
                raise ValueError("rename leaves the fixture directory")
            event["destination"] = Path(event["destination"]).name
        if call in {"open", "openat"}:
            event["flags"] = args[1 if call == "open" else 2]
        if call in {"read", "pread", "write", "pwrite"}:
            offset = args[3] if call in {"pread", "pwrite"} else fd_position(tid, fd)
            event.update(offset=offset, requested=args[2])
            if offset == 0 and args[2] == 8192 and path.endswith(".mca") and call in {"write", "pwrite"}:
                event["header"] = os.pread(self.memory, 8192, args[1]).hex()
        if call in {"seek", "truncate"}:
            event["offset"] = args[1]
        self.ordinal += 1
        event["ordinal"] = self.ordinal
        fault = self.plan["fault"]
        if fault and fault["effect"] == "ceiling":
            if self.ordinal >= fault["ordinal"] and path.endswith(".mca"):
                limit = fault["limit"]
                if call in {"write", "pwrite"} and event["offset"] + args[2] > limit:
                    prefix = max(0, limit - event["offset"])
                    self.fired = True
                    fault = dict(effect="short" if prefix else "error", prefix=prefix, errno=errno.EFBIG)
                elif call == "truncate" and args[1] > limit:
                    self.fired = True
                    fault = dict(effect="error", errno=errno.EFBIG)
                else:
                    fault = None
            else:
                fault = None
        elif fault and self.ordinal == fault["ordinal"]:
            if fault.get("temporary") and not event["file"].endswith(".tmp"):
                raise ValueError(f"expected temporary file: {event}")
            if self.fired or any(event.get(key) != value for key, value in fault["selector"].items()):
                raise ValueError(f"fault selector mismatch: {event}")
            self.fired = True
        else:
            fault = None
        self.pending[tid] = event, fault
        if not fault:
            return
        effect = fault["effect"]
        if effect == "kill-entry":
            self.kill({**event, "fault": effect, "kernel": None, "delivered": None})
        elif effect in {"error", "zero"}:
            modify(tid, orig_rax=-1)
        elif effect in {"prefix-error", "short", "kill-prefix"}:
            prefix = fault["prefix"]
            if not 0 < prefix < event["requested"]:
                raise ValueError(f"invalid write prefix: {fault}, {event}")
            modify(tid, rdx=prefix)
        elif effect == "disappear":
            os.unlink(path)

    def kill(self, event):
        self.emit(event)
        os.kill(self.leader, signal.SIGKILL)
        self.killed = True

    def exit(self, tid, result):
        entry = self.pending.pop(tid, None)
        if entry is None:
            return
        event, fault = entry
        delivered = result
        if fault:
            effect = fault["effect"]
            event["fault"] = effect
            if effect == "disappear" and result != -errno.ENOENT:
                raise ValueError(f"unlink did not observe disappearance: {event}, result {result}")
            if effect in {"prefix-error", "short", "kill-prefix"} and result != fault["prefix"]:
                raise ValueError(f"kernel transferred {result}, expected {fault['prefix']}")
            if effect in {"full-error", "kill-exit"}:
                if result < 0 or ("requested" in event and result != event["requested"]):
                    raise ValueError(f"missing full effect: {event}, result {result}")
            if effect in {"kill-exit", "kill-prefix"}:
                self.kill({**event, "kernel": result, "delivered": None})
                return
            if effect in {"error", "zero", "prefix-error", "full-error"}:
                delivered = 0 if effect == "zero" else -fault["errno"]
                modify(tid, rax=delivered)
        self.emit({**event, "kernel": result, "delivered": delivered})

    def run(self):
        leader_status = None
        info = SyscallInfo()
        seen = {self.leader}
        while True:
            try:
                tid, status = os.waitpid(-1, WALL)
            except ChildProcessError:
                break
            if not os.WIFSTOPPED(status):
                self.pending.pop(tid, None)
                if tid == self.leader:
                    leader_status = os.waitstatus_to_exitcode(status)
                continue
            stop = os.WSTOPSIG(status)
            deliver = 0
            if status >> 16 == 4:  # TRACEEXEC invalidates the old /proc memory handle.
                if self.memory is not None:
                    os.close(self.memory)
                self.memory = os.open(f"/proc/{tid}/mem", os.O_RDONLY)
            elif stop == signal.SIGTRAP | 0x80:
                ptrace(GET_SYSCALL_INFO, tid, C.sizeof(info), C.byref(info))
                if info.arch != 0xC000003E:
                    raise ValueError("unexpected syscall architecture")
                if self.memory is not None and not self.killed:
                    if info.op == 1:
                        self.entry(tid, info.number, info.args)
                    elif info.op == 2:
                        self.exit(tid, C.c_int64(info.number).value)
                    else:
                        raise ValueError(f"unexpected syscall stop {info.op}")
            elif not status >> 16 and (tid in seen or stop != signal.SIGSTOP):
                deliver = stop
            seen.add(tid)
            try:
                ptrace(SYSCALL, tid, data=deliver)
            except ProcessLookupError:
                if not self.killed:
                    raise
        if self.memory is not None:
            os.close(self.memory)
        if self.killed and leader_status != -signal.SIGKILL:
            raise ValueError(f"unexpected death status {leader_status}")
        self.emit({"exit": leader_status, "injected_kill": self.killed})
        if self.killed:
            return 128 + signal.SIGKILL
        return leader_status if leader_status is not None and leader_status >= 0 else 1


def main():
    plan, log, *command = sys.argv[1:]
    child = os.fork()
    if child == 0:
        ptrace(TRACEME, 0)
        os.kill(os.getpid(), signal.SIGSTOP)
        os.execvp(command[0], command)
    _, status = os.waitpid(child, 0)
    if not os.WIFSTOPPED(status):
        raise RuntimeError(f"child failed to enter tracing: {status}")
    ptrace(SETOPTIONS, child, data=OPTIONS)
    ptrace(SYSCALL, child)
    with open(log, "w") as stream:
        return Trace(child, Path(plan), stream).run()


if __name__ == "__main__":
    sys.exit(main())
