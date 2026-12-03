#!/usr/bin/env python3
"""User-mode AArch64 Linux runner on Unicorn (QEMU's ARM64 CPU model).

Loads a *static* AArch64 ELF, emulates the ARM64 instructions, and services Linux
syscalls in Python. This lets the project execute its real cross-compiled ARM64
binary -- including the native AArch64 JIT, which emits and runs ARM64 code at
runtime -- on a machine that has no ARM64 hardware and no qemu-user.

Optional dev tool; requires `pip install unicorn`. The Simorgh crate itself stays
dependency-free Rust.

Usage:  PYTHONPATH=<unicorn> python3 tools/arm64_run.py ./prog_arm64 [args...]

Honesty: this is instruction-level emulation, not ARM64 silicon. Timing/MIPS
numbers measured through it are NOT representative of real ARM64 hardware; it is
used to prove *correctness* of the native ARM64 execution path.
"""
import struct, sys, time
from unicorn import Uc, UC_ARCH_ARM64, UC_MODE_LITTLE_ENDIAN, UC_HOOK_INTR
from unicorn.arm64_const import UC_ARM64_REG_X0, UC_ARM64_REG_X8, UC_ARM64_REG_SP, UC_ARM64_REG_PC

PAGE = 0x1000
STACK = 0x7F00_0000_0000
STACK_SZ = 0x800000
MMAP_BASE = 0x7E00_0000_0000
ENOSYS, ENOENT, EINVAL, EBADF = -38, -2, -22, -9


def align_up(x, a=PAGE):
    return (x + a - 1) & ~(a - 1)


class Runner:
    def __init__(self, path, argv=None, trace_syscalls=False):
        self.mu = Uc(UC_ARCH_ARM64, UC_MODE_LITTLE_ENDIAN)
        self.mmap_next = MMAP_BASE
        self.exit_code = None
        self.unimplemented = {}
        self.out = bytearray()
        self.trace = trace_syscalls
        self.fds = {0: None, 1: None, 2: None}
        self.load(path)
        self.setup_stack(argv or [path])
        self.mu.hook_add(UC_HOOK_INTR, self.on_intr)

    # ---- ELF loading ----
    def load(self, path):
        d = open(path, 'rb').read()
        if d[:4] != b'\x7fELF' or d[4] != 2:
            raise SystemExit("need an ELF64 image")
        if struct.unpack_from('<H', d, 18)[0] != 0xB7:
            raise SystemExit("need an AArch64 (e_machine=0xB7) image")
        self.entry = struct.unpack_from('<Q', d, 24)[0]
        phoff = struct.unpack_from('<Q', d, 32)[0]
        phentsize, phnum = struct.unpack_from('<HH', d, 54)
        self.phdr_va = 0
        top = 0
        for i in range(phnum):
            off = phoff + i * phentsize
            p_type = struct.unpack_from('<I', d, off)[0]
            p_offset, p_vaddr, _, p_filesz, p_memsz = struct.unpack_from('<5Q', d, off + 8)
            if p_type == 6:  # PT_PHDR
                self.phdr_va = p_vaddr
            if p_type != 1:  # PT_LOAD
                continue
            base = p_vaddr & ~(PAGE - 1)
            end = align_up(p_vaddr + p_memsz)
            try:
                self.mu.mem_map(base, end - base)
            except Exception:
                pass  # overlapping segments
            self.mu.mem_write(p_vaddr, d[p_offset:p_offset + p_filesz])
            top = max(top, end)
        self.brk_base = align_up(top)
        self.mu.mem_map(self.brk_base, PAGE)
        self.brk_cur = self.brk_base + PAGE

    def setup_stack(self, argv):
        self.mu.mem_map(STACK, STACK_SZ)
        sp = STACK + STACK_SZ - 0x2000
        strs = []
        for a in argv:
            b = a.encode() + b'\0'
            sp -= len(b)
            self.mu.mem_write(sp, b)
            strs.append(sp)
        # platform string + 16 random bytes for AT_RANDOM
        sp -= 8; self.mu.mem_write(sp, b'aarch64\0'); plat = sp
        rnd = STACK + STACK_SZ - 0x100
        self.mu.mem_write(rnd, bytes(range(16)))
        sp &= ~15
        # auxv: AT_HWCAP=0 (no LSE/etc), AT_PAGESZ, AT_RANDOM, AT_PLATFORM, AT_EXECFN
        auxv = [(16, 0), (6, PAGE), (25, rnd), (15, plat), (31, strs[0]), (0, 0)]
        items = [len(argv)] + strs + [0] + [0]  # argc, argv[], NULL, envp NULL
        for t, v in auxv:
            items += [t, v]
        sp -= len(items) * 8
        sp &= ~15
        self.mu.mem_write(sp, b''.join(struct.pack('<Q', x) for x in items))
        self.mu.reg_write(UC_ARM64_REG_SP, sp)

    # ---- helpers ----
    def rd(self, n):
        return self.mu.reg_read(UC_ARM64_REG_X0 + n)

    def mem(self, addr, n):
        return bytes(self.mu.mem_read(addr, n))

    def alloc(self, size, addr=0):
        sz = max(align_up(size), PAGE)
        if addr:
            base = addr & ~(PAGE - 1)
            try:
                self.mu.mem_map(base, sz)
            except Exception:
                pass
            return addr
        a = self.mmap_next
        self.mu.mem_map(a, sz)
        self.mmap_next += sz + PAGE
        return a

    def on_intr(self, mu, intno, user):
        nr = self.rd(8)
        a = [self.rd(i) for i in range(6)]
        r = self.syscall(nr, a)
        if self.trace:
            print(f"[svc {nr} ({a[0]:#x},{a[1]:#x},{a[2]:#x}) -> {r:#x}]", file=sys.stderr)
        mu.reg_write(UC_ARM64_REG_X0, r & 0xFFFF_FFFF_FFFF_FFFF)

    def write_out(self, fd, data):
        if fd in (1, 2):
            self.out += data
        return len(data)

    # ---- Linux syscall surface (enough for Rust std + the test harness) ----
    def syscall(self, nr, a):
        if nr == 64:                                   # write
            return self.write_out(a[0], self.mem(a[1], a[2]))
        if nr == 66:                                   # writev
            total = 0
            for i in range(a[2]):
                base, ln = struct.unpack('<QQ', self.mem(a[1] + i * 16, 16))
                if ln:
                    total += self.write_out(a[0], self.mem(base, ln))
            return total
        if nr in (93, 94):                             # exit / exit_group
            self.exit_code = a[0] & 0xFF
            self.mu.emu_stop()
            return 0
        if nr == 214:                                  # brk
            if a[0] == 0:
                return self.brk_cur
            want = align_up(a[0])
            if want > self.brk_cur:
                self.mu.mem_map(self.brk_cur, want - self.brk_cur)
            self.brk_cur = max(want, self.brk_base)
            return a[0]
        if nr == 222:                                  # mmap
            return self.alloc(a[1], a[0] if (a[3] & 0x10) else 0)
        if nr == 215: return 0                         # munmap
        if nr == 226: return 0                         # mprotect
        if nr == 233: return 0                         # madvise
        if nr == 29:                                   # ioctl
            if a[1] == 0x5413:                         # TIOCGWINSZ
                self.mu.mem_write(a[2], struct.pack('<4H', 24, 80, 0, 0))
                return 0
            return ENOENT
        if nr == 96: return 1                          # set_tid_address
        if nr == 99: return 0                          # set_robust_list
        if nr in (134, 135): return 0                  # rt_sigaction / rt_sigprocmask
        if nr == 132: return 0                         # sigaltstack
        if nr == 172: return 1                         # getpid
        if nr == 174: return 1                         # gettid
        if nr == 178: return 1                         # gettid (alt)
        if nr == 124: return 0                         # sched_yield
        if nr == 98: return 0                          # futex
        if nr == 73: return 0                          # ppoll -> no events
        if nr == 130:                                  # tkill (abort path)
            self.exit_code = 128 + (a[1] & 0x7F)
            self.mu.emu_stop()
            return 0
        if nr == 131:                                  # tgkill
            self.exit_code = 128 + (a[2] & 0x7F)
            self.mu.emu_stop()
            return 0
        if nr == 129:                                  # kill
            self.exit_code = 128 + (a[1] & 0x7F)
            self.mu.emu_stop()
            return 0
        if nr == 113:                                  # clock_gettime
            t = time.monotonic_ns()
            self.mu.mem_write(a[1], struct.pack('<QQ', t // 10**9, t % 10**9))
            return 0
        if nr == 169:                                  # gettimeofday
            t = time.time()
            self.mu.mem_write(a[0], struct.pack('<QQ', int(t), int((t % 1) * 1e6)))
            return 0
        if nr == 160:                                  # uname
            fields = [b'Linux', b'arm64', b'6.1.0', b'#1 SMP', b'aarch64', b'(none)']
            self.mu.mem_write(a[0], b''.join(f.ljust(65, b'\0') for f in fields))
            return 0
        if nr == 261:                                  # prlimit64
            if a[2]:
                self.mu.mem_write(a[2], struct.pack('<QQ', 8 * 1024 * 1024, 0xFFFF_FFFF_FFFF_FFFF))
            return 0
        if nr == 278:                                  # getrandom
            self.mu.mem_write(a[0], bytes((i * 37 + 11) & 0xFF for i in range(a[1])))
            return a[1]
        if nr == 293: return 0                         # rseq
        if nr == 123:                                  # sched_getaffinity
            n = min(a[1], 8)
            self.mu.mem_write(a[2], b'\x01'.ljust(n, b'\0'))
            return n
        if nr == 179:                                  # sysinfo
            self.mu.mem_write(a[0], b'\0' * 112)
            return 0
        if nr == 57: return 0                          # close
        if nr == 56: return ENOENT & 0xFFFF_FFFF_FFFF_FFFF   # openat
        if nr == 63: return 0                          # read
        if nr == 80: return 0                          # fstat
        if nr == 79: return ENOENT & 0xFFFF_FFFF_FFFF_FFFF   # fstatat/newfstatat
        if nr == 78: return EINVAL & 0xFFFF_FFFF_FFFF_FFFF   # readlinkat
        if nr == 220: return ENOSYS & 0xFFFF_FFFF_FFFF_FFFF  # clone (run --test-threads=1)
        self.unimplemented[nr] = self.unimplemented.get(nr, 0) + 1
        return ENOSYS & 0xFFFF_FFFF_FFFF_FFFF

    def run(self):
        try:
            self.mu.emu_start(self.entry, 0)
        except Exception as e:
            self.flush()
            print(f"[emulation stopped: {e}] PC={self.mu.reg_read(UC_ARM64_REG_PC):#x}", file=sys.stderr)
            return None
        self.flush()
        if self.unimplemented:
            print(f"[unimplemented syscalls: {self.unimplemented}]", file=sys.stderr)
        return self.exit_code

    def flush(self):
        sys.stdout.buffer.write(bytes(self.out))
        sys.stdout.buffer.flush()
        self.out.clear()


if __name__ == '__main__':
    if len(sys.argv) < 2:
        raise SystemExit(__doc__)
    r = Runner(sys.argv[1], sys.argv[1:], trace_syscalls=bool(__import__('os').environ.get('ARM64_TRACE')))
    code = r.run()
    sys.exit(code if code is not None else 1)
