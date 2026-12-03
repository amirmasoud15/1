#!/usr/bin/env python3
"""Stage-14 cross-validation: run the AArch64 blocks emitted by jit_a64 on
Unicorn (QEMU's ARM64 CPU model) and confirm they match the mini-emulator's
results. This proves the encodings are genuine ARM64 and a64emu is faithful.
Reads /tmp/a64_verify.bin (produced by tools/a64_verify.rs)."""
import struct, sys
from unicorn import Uc, UC_ARCH_ARM64, UC_MODE_LITTLE_ENDIAN
from unicorn.arm64_const import (UC_ARM64_REG_X0, UC_ARM64_REG_X19, UC_ARM64_REG_X30,
                                 UC_ARM64_REG_SP, UC_ARM64_REG_PC)

CODE = 0x10000; CTX = 0x20000; STACK = 0x30000; SENT = 0x40000
XREGS = [UC_ARM64_REG_X0 + i for i in range(31)]

def run_case(code, init_ctx, exp_r, exp_flags, exp_rip, exp_steps, exp_xmm, name):
    mu = Uc(UC_ARCH_ARM64, UC_MODE_LITTLE_ENDIAN)
    mu.mem_map(CODE, 0x10000); mu.mem_map(CTX, 0x10000)
    mu.mem_map(STACK, 0x10000); mu.mem_map(SENT, 0x1000)
    mu.mem_write(CODE, code)
    ctx = bytearray(init_ctx)
    # zero the opaque/helper pointers (unused by register-only blocks)
    ctx[152:224] = b"\x00" * 72  # opaque + 8 helpers; keep budget@224
    mu.mem_write(CTX, bytes(ctx))
    mu.reg_write(UC_ARM64_REG_X0, CTX)
    mu.reg_write(UC_ARM64_REG_SP, STACK + 0x100)
    mu.reg_write(UC_ARM64_REG_X30, SENT)
    try:
        mu.emu_start(CODE, SENT, count=2_000_000)
    except Exception as e:
        return f"{name}: UNICORN ERROR {e}"
    raw = mu.mem_read(CTX, 512)
    r = struct.unpack_from("<16Q", raw, 0)
    flags = struct.unpack_from("<Q", raw, 128)[0]
    rip = struct.unpack_from("<Q", raw, 136)[0]
    steps = struct.unpack_from("<Q", raw, 144)[0]
    xmm = [struct.unpack_from("<QQ", raw, 256 + 16 * i) for i in range(16)]
    xmm = [(hi << 64) | lo for lo, hi in xmm]
    ok = (list(r) == exp_r and (flags & 0xCD5) == (exp_flags & 0xCD5)
          and rip == exp_rip and steps == exp_steps and xmm == exp_xmm)
    if ok:
        return f"{name}: OK  (rax={r[0]:#x} flags={flags & 0xCD5:#x} rip={rip:#x} steps={steps})"
    bad_x = [i for i in range(16) if xmm[i] != exp_xmm[i]]
    return (f"{name}: MISMATCH\n  unicorn r={list(r)}\n  a64emu  r={exp_r}\n"
            f"  xmm differs at {bad_x}\n"
            f"  flags u={flags & 0xCD5:#x} a={exp_flags & 0xCD5:#x} rip u={rip:#x} a={exp_rip:#x} steps u={steps} a={exp_steps}\n"
            + "".join(f"    xmm{i}: u={xmm[i]:#034x} a={exp_xmm[i]:#034x}\n" for i in bad_x))

def main():
    data = open("/tmp/a64_verify.bin", "rb").read()
    off = 0; passed = 0; total = 0
    while off < len(data):
        clen = struct.unpack_from("<I", data, off)[0]; off += 4
        code = data[off:off+clen]; off += clen
        init_ctx = data[off:off+512]; off += 512
        exp_r = list(struct.unpack_from("<16Q", data, off)); off += 128
        exp_flags, exp_rip, exp_steps = struct.unpack_from("<3Q", data, off); off += 24
        exp_xmm = []
        for i in range(16):
            lo, hi = struct.unpack_from("<QQ", data, off); off += 16
            exp_xmm.append((hi << 64) | lo)
        nlen = data[off]; off += 1
        name = data[off:off+nlen].decode(); off += nlen
        total += 1
        res = run_case(code, init_ctx, exp_r, exp_flags, exp_rip, exp_steps, exp_xmm, name)
        print(res)
        if res.endswith(")") and ": OK" in res: passed += 1
    print(f"\n{passed}/{total} blocks identical on real ARM64 (Unicorn/QEMU)")
    sys.exit(0 if passed == total else 1)

if __name__ == "__main__":
    main()
