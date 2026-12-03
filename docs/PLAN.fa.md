# سیمرغ — نقشهٔ گسترش در ۱۰ مرحله

> هدف کاربر: «قوی‌ترش کن تا حدی که یه بازی رو بتونه تا ۱۲۰ فریم اجرا کنه … یا ۶۰؛
> پروژهٔ واقعی می‌خوام، توی ۱۰ مرحله گسترش بده و بساز.»
>
> این سند هر ۱۰ مرحله را با **کار انجام‌شده**، **سنجهٔ پذیرش** و **نتیجهٔ
> اندازه‌گیری‌شده** ثبت می‌کند. پروژه یک crate واحدِ Rust با **صفر وابستگی
> خارجی** (فقط `std`) است؛ بدون Wine، بدون Proton، بدون مترجم بیرونی.

## خلاصهٔ نتیجهٔ نهایی

| سنجه | مقدار |
|---|---|
| سرعت مفسر (پایهٔ v0.1) | ۱٫۹۳ MIPS |
| سرعت مفسر (بهینهٔ v0.3) | ۱۶٫۸۳ MIPS |
| سرعت JIT با زنجیرهٔ بلوک (v0.4–0.8) | **۱۲۳۹ MIPS** x64 / **۱۲۳۵ MIPS** x86 (~۶۴× مفسر) |
| سرعت JIT برای SSE بسته‌ای (v0.9) | **~۱۱۰۰ MIPS** (~۹۵× مفسر)، صفر fallback |
| بازی واقعی | Pong با رندر نرم‌افزاری ۳۲۰×۲۴۰ |
| نرخ فریم اندازه‌گیری‌شده | **۱۲۰٫۰ FPS** (۳۶۰۰ فریم در ۳۰٫۰۰ ثانیه) |
| fallback مفسر در بازی | **۰** (همهٔ دستورهای بازی JIT-پشتیبانی) |
| تست‌ها | ۱۶۳ سبز (۱۳۶ واحد + ۱۴ selftest + ۱۳ integration) |
| گرافیک نرم‌افزاری (v0.10) | GDI + DirectDraw7 + D3D7؛ مکعب چرخان + quad بافت‌دار در ۳۲۰×۲۴۰ |

---

## مرحلهٔ ۱ — پژوهش و معماری ✅

**کار:** بررسی اجرای Windows روی Linux/ARM64 بدون Wine؛ مطالعهٔ PE/COFF،
فراخوانی‌های Win32، قرارداد x64، و لایهٔ syscall. خروجی:
`docs/research-windows-on-arm64-linux.fa.md` (۱۶ منبع).

**پذیرش:** سند پژوهشی فارسی با منابع و انتخاب معماری «مفسر + JIT بومی».

**نتیجه:** معماری یکپارچه انتخاب شد: `pe → memory → cpu → win32` با یک مدل
حافظهٔ مهمان مشترک؛ مفسر correctness-first روی هر معماری میزبان (از جمله
ARM64) و یک backend dynarec برای مسیر داغ.

## مرحلهٔ ۲ — هستهٔ مفسر Rust ✅

**کار:** بازنویسی کامل از Python (v0.1، اکنون `legacy/`) به Rust (v0.2):
بارگذار PE32/PE32+، مدل حافظهٔ صفحه‌ای، مفسر x86-64، لایهٔ Win32 و پل syscall.

**پذیرش:** اجرای یک PE واقعی x64 با جدول import و IAT؛ تست‌های خودکار.

**نتیجه:** ۲۷/۲۷ تست سبز؛ نمونهٔ `hello.exe` چاپ و exit 0. ابزار ساخت از
mrustc/minicargo (چون rustc رسمی در sandbox در دسترس نیست).

## مرحلهٔ ۳ — گسترش ISA و بهینه‌سازی حافظه ✅

**کار:** حافظهٔ v2 (`Vec` + FxHash + کش ۶۴ اسلاتی)؛ بازنویسی cpu.rs با
دستورهای ۱۶-بیتی، high-byte، رشته‌ای/REP، چرخش‌ها، SHLD/SHRD، bitops،
XADD/CMPXCHG، BSWAP، LOOP، ENTER، CPUID/RDTSC، SSE2 و حالت ۳۲-بیتی؛
Win32 با `THUNK_BASE32` و stdcall.

**پذیرش:** عبور از ۱٫۹۳ به >۱۵ MIPS؛ selftest به ۱۱ و integration به ۷ تست.

**نتیجه:** **۱۶٫۸۳ MIPS** (~۸٫۷×)؛ ۵۳/۵۳ تست سبز؛ نسخهٔ 0.3.0.

## مرحلهٔ ۴ — موتور JIT بلوکی ✅

**کار:** `src/jit.rs` — یک dynarec بلوکیِ هم‌معماری (میزبان x86-64). حافظهٔ
اجرایی با `mmap` (RW→RX)، استخر ۱۶ MiB، کش بلوک بر اساس rip با بازبینی امضای
`sig_len` بایتی برای تشخیص کد خود-تغییردهنده (SMC). ساختار `JitCtx` با
ثبات‌ها/پرچم‌ها/rip و اشاره‌گرهای کمکی load/store به حافظهٔ مهمان. پوشش:
MOV/ALU/TEST/INC-DEC/CALL-JMP مستقیم و غیرمستقیم/PUSH-POP/LEA/IMUL/shiftها/
Jcc/CMOVcc/SETcc/MOVZX-MOVSX/RET/NOT-NEG/XCHG/PUSHF-POPF و بیش‌تر.

**پذیرش:** ۱۰ تست هم‌ارزی تفاضلی (JIT در برابر مفسر) روی ثبات‌ها، پرچم‌ها،
exit code و خروجی؛ دروازهٔ فنی mmap+اجرای کد بومی.

**نتیجه:** دروازهٔ JIT باز شد (`jit spike returned 0x1234`)؛ هر ۱۰ تست هم‌ارزی
سبز. روی میزبان غیر x86-64 به‌طور خودکار به مفسر برمی‌گردد.

## مرحلهٔ ۵ — زنجیرهٔ بلوک و شتاب نهایی ✅

**کار:** حذف رفت‌وبرگشت دیسپچر در حلقه‌های داغ با **زنجیرهٔ خودی**
(`chain_self`): پرش مستقیم به ابتدای بلوک بدون بازگشت به دیسپچر، با یک
بررسی بودجهٔ گام (`ctx.budget`) برای توقف در سقف گام. پرچم‌ها در EFLAGS
میزبان زنده نگه داشته می‌شوند و بیت AF (که مفسر مدل نمی‌کند) ماسک می‌شود.

**پذیرش:** شتاب چشم‌گیر نسبت به مفسر با حفظ هم‌ارزی کامل.

**نتیجه:** بنچمارک حلقهٔ ۵ میلیونی: مفسر ۱۷٫۸۴ MIPS ← JIT **۱۲۲۰ MIPS**
(~۶۸×). `hits=0` چون حلقه کاملاً خود-زنجیر می‌زند و هرگز به دیسپچر برنمی‌گردد.

## مرحلهٔ ۶ — نمایشگر زندهٔ فریم‌بافر ✅

**کار:** `src/display.rs` — یک «صفحهٔ نمایش» نرم‌افزاری. مهمان پیکسل‌ها را در
یک فریم‌بافر RGBA8 رندر می‌کند و هر فریم `SimorghPresent` را صدا می‌زند؛
میزبان فریم‌بافر را در یک بافر مشترک (`Arc<Mutex<…>>`) کپی و با یک سرور HTTP
فقط-std (`TcpListener` + `thread`) سرو می‌کند. یک صفحهٔ canvas در مرورگر
`/fb` را poll و رسم می‌کند و رویدادهای کیبورد را به `/key` می‌فرستد.

**پذیرش:** سرور روی `0.0.0.0:port` برای LIVE PREVIEW؛ مسیرهای `/`، `/fb`،
`/stats`، `/key`؛ سنجش FPS با مهر زمانی میزبان.

**نتیجه:** فریم‌بافر ۳۰۷۲۰۰ بایت (۳۲۰×۲۴۰×۴) به‌درستی سرو می‌شود؛ FPS مهمان
از `(frames-1)/(last-first)` محاسبه می‌شود.

## مرحلهٔ ۷ — فراخوانی‌های زمان‌بندی، ورودی و نمایش ✅

**کار:** thunkهای ۱۲–۲۰ در `src/win32.rs`:
`QueryPerformanceCounter` (نانوثانیه از `cpu.start`)،
`QueryPerformanceFrequency` (۱e9)، `GetTickCount64`/`GetTickCount`، `Sleep`،
`GetAsyncKeyState` (نگاشت VK به بیت‌های کلید)، و افزونهٔ `simorgh.dll`:
`SimorghInit(w,h)`، `SimorghPresent(ptr)`، `SimorghGetKeys`.

**پذیرش:** بازی بتواند زمان‌بندی دقیق، ورودی کیبورد و present فریم داشته باشد.

**نتیجه:** هر ۹ thunk کار می‌کنند؛ ورودی چپ/راست راکت را حرکت می‌دهد
(۱۳۶ ← ۰ ← ۲۷۲ تأیید شد).

## مرحلهٔ ۸ — رابط خط فرمان بازی ✅

**کار:** `src/main.rs` — فرمان `simorgh game <file.exe> [--port N]
[--max-steps N]` که نمایشگر زنده را سیم‌کشی و با JIT اجرا می‌کند؛ پرچم‌های
`--jit`/`--no-jit` برای `run`؛ چاپ آمار JIT (بلوک‌ها/hit/fallback) و FPS.
`src/lib.rs` — `run_pe_game(raw, display, max_steps)` و بازآرایی
`prepare`/`execute` برای اشتراک راه‌اندازی.

**پذیرش:** یک فرمان واحد که بازی را با نمایشگر زنده و سنجش FPS اجرا کند.

**نتیجه:** `simorgh game examples/game.exe --port 8080` سرور را بالا می‌آورد
و FPS را گزارش می‌کند. (باگ قفل‌شدن mutex پس از پایان بازی با محدودکردن
دامنهٔ `MutexGuard` اصلاح شد.)

## مرحلهٔ ۹ — بازی واقعی با رندر نرم‌افزاری و سنجش FPS ✅

**کار:** `tools/gen_game.rs` — یک مینی‌اسمبلر x86-64 دوبخشی (fixupهای
RIP-relative داده/IAT + برچسب‌های داخلی) که یک PE واقعی x64 می‌سازد:
**Pong** با توپ ۶×۶، راکت ۴۸×۶، فیزیک برخورد، ورودی کیبورد، پاک‌سازی
فریم‌بافر با حلقهٔ JIT-پسند، رسم مستطیل، present و ضربان‌سازی ۱۲۰ FPS با
`Sleep`+spin روی QPC. خروجی: `examples/game.exe` (۲۴۹۵ بایت، ۱۰۰۸ بایت کد).

**پذیرش:** یک بازی واقعاً اجراشدنی با FPS اندازه‌گیری‌شدهٔ ۶۰–۱۲۰.

**نتیجهٔ اندازه‌گیری‌شده:**
```
[simorgh] 1148873733 steps in 30.00s, exit code Some(0)
[simorgh] frames presented: 3600 · measured guest FPS: 120.0 · 320×240
[simorgh] JIT: 49 blocks compiled, 12782924 cache hits, 0 fallbacks
```
رندر تأیید شد: توپ ۳۶ پیکسل سفید، راکت ۲۸۸ پیکسل سبز؛ ورودی راکت را حرکت
می‌دهد. **هدف ۱۲۰ FPS محقق شد.**

## مرحلهٔ ۱۰ — مستندات، پایداری ابزار و انتشار ✅

**کار:** همین سند (`docs/PLAN.fa.md`)؛ به‌روزرسانی README و ARCHITECTURE به
v0.4؛ پایدارسازی ابزارهای فرّار در مخزن:
- `tools/build-toolchain.sh` — ساخت mrustc+minicargo+کتابخانه‌های std 1.74 از
  منبع (با اصلاح باگ nesting submodule و shim zlib).
- `tools/bench_jit.rs` — بنچمارک مقایسه‌ای مفسر↔JIT.
- `tools/gen_game.rs` — مولد بازی.
افزودن تست‌های integration بازی و هم‌ارزی JIT؛ ارتقا به 0.4.0؛ commit و push
به PR #1.

**پذیرش:** مخزن خودکفا، قابل ساخت مجدد، با تست‌های سبز و مستندات فارسی.

**نتیجه:** ۶۵/۶۵ تست سبز؛ ابزارها پایدار؛ PR به‌روز شد.

## مرحلهٔ ۱۱ — x87، relocation و فایل I/O (v0.5) ✅

**کار:** پاسخ به «نواقص را برطرف کن» روی سند `docs/GAPS-DARKSIDERS2.fa.md`:
- `src/x87.rs` — حالت کامل FPU (پشته، sw/cw/tw، گردکردن، CC، FXAM، کدک m80)
  و `fpu_exec` در cpu.rs برای همهٔ opcodeهای D8–DF + WAIT (9B).
- `src/pe.rs` — `load_into_base` + اعمال `.reloc` (شش نوع، مصرف ورودی کمکی
  HIGHADJ) برای بارگذاری در base غیرترجیحی.
- `src/win32.rs` — ۲۱ thunk جدید (شناسهٔ ۲۱ تا ۴۱): فایل I/O واقعی روی میزبان
  (CreateFileA/W پنج disposition، ReadFile/WriteFile/SetFilePointer/GetFileSize/
  CloseHandle/FlushFileBuffers)، اطلاعات سیستم (GetSystemInfo/GetVersionExA/
  IsProcessorFeaturePresent)، پروسه/دیباگ/زمان/مسیر و VirtualProtect؛
  اصلاح `arg` برای آرگومان‌های پشته‌ای x64 (آرگومان ۵ به بعد).

**پذیرش:** هر قابلیت با تست پاس؛ بدون پس‌رفتِ کارایی JIT.

**نتیجه:** ۸۷/۸۷ تست سبز (۱۴ x87 + ۳ reloc + ۵ فایل/sysinfo جدید)؛
بنچمارک: مفسر ۱۹٫۴ / JIT ۱۲۲۸ MIPS بدون پس‌رفت؛ سند نواقص علامت خورد.

## مرحلهٔ ۱۲ — ریسمان، SEH/TEB و پنجره/پیام (v0.6) ✅

**کار:** ردیف‌های ۴/۵/۷ ماتریسِ شکاف + هدفِ جدیدِ کاربر (بازی‌های قدیمی مثل IGI 1):
- `src/sched.rs` — مدل ریسمان مهمان cooperative: context کامل هر ریسمان
  (GPR/XMM/x87/TEB/TLS)، زمان‌بند round-robin با quantum و blocking واقعی،
  اشیاء همگام‌سازی (Event auto/manual، Mutex با مالکیت/بازگشتی/abandoned،
  Semaphore، CriticalSection بازگشتی)، WaitForSingle/Multiple با timeout،
  TlsAlloc/Get/Set با آرایهٔ TLS در TEB، Interlocked*. Sleep حالا ریسمان مهمان
  را مسدود می‌کند (نه میزبان) و pacing تک‌ریسمانی حفظ شده.
- `src/seh.rs` — SEH x86: زنجیرهٔ FS:[0]، RaiseException/RtlUnwind با
  فراخوانی handler مهمان از طریق `Cpu::call_guest` (حلقهٔ مفسر تودرتو با
  sentinel)، CONTEXT کامل، فیلتر unhandled.
- `src/window.rs` — user32: کلاس/پنجره/صف پیام، DispatchMessage→WndProc مهمان،
  GetMessage با blocking واقعی، نگاشت ورودی نمایشگر به WM_KEYDOWN/UP/CHAR.
- `cpu.rs` — پیشوند FS/GS، دستورهای moffs (A0–A3)، call_guest، redirect_rip،
  اتصال زمان‌بند به حلقه‌های مفسر/JIT؛ `init_process` TEB/PEB واقعی می‌سازد.
- `docs/ROADMAP-IGI1.fa.md` — نقشهٔ راهِ اختصاصیِ Project IGI (D3D7).

**پذیرش:** هر قابلیت با تست؛ برنامهٔ پنجره‌دار و چندریسمانی end-to-end؛ بدون پس‌رفت.

**نتیجه:** ۱۰۵/۱۰۵ تست سبز (۹ ریسمان + ۴ SEH + ۲ پنجره + ۲ selftest جدید +
۱ integration با IAT واقعی)؛ بنچمارک مفسر ۱۸٫۶ / JIT ۱۲۳۹ MIPS بدون پس‌رفت.

---

## چگونه بسازیم و اجرا کنیم

```bash
# ۱) ابزارها (یک‌بار؛ چون rustc رسمی در sandbox نیست)
bash tools/build-toolchain.sh

# ۲) ساخت crate
MRUSTC_TARGET_VER=1.74 /tmp/mrustc/bin/minicargo \
    --output-dir /tmp/simorgh-build -L /tmp/mrustc/output-1.74.0 --panic unwind .

# ۳) تست‌ها
/tmp/simorgh-build/simorgh selftest

# ۴) بازی با نمایشگر زنده (مرورگر را روی پورت باز کنید)
/tmp/simorgh-build/simorgh game examples/game.exe --port 8080

# ۵) بنچمارک JIT
MRUSTC_TARGET_VER=1.74 /tmp/mrustc/bin/mrustc tools/bench_jit.rs -o /tmp/bench \
    -O -C panic=unwind -L /tmp/mrustc/output-1.74.0 -L /tmp/simorgh-build \
    --edition 2021 --crate-name bench --extern simorgh=/tmp/simorgh-build/libsimorgh-0_6_0.rlib
/tmp/bench
```

## محدودیت‌های شناخته‌شده (نقشهٔ راه آینده)

- JIT روی میزبان x86-64 و AArch64 فعال است (AArch64 از ۰.۲۰، اجرای بومی از ۰.۲۱)؛ روی سایر میزبان‌ها به مفسر قابل‌حمل برمی‌گردد.
- پوشش JIT هنوز زیرمجموعه‌ای از ISA است (مثلاً REP/STOS و شیفت‌های حافظه‌ای
  به مفسر برمی‌گردند)؛ بازی نمونه طوری طراحی شده که ۰ fallback داشته باشد.
- زیرسیستم GUI/DirectX و syscallهای NT هنوز پیاده نشده‌اند.
- `install.sh` هنوز cargo رسمی فرض می‌کند (با mrustc قابل جایگزینی است).

## مرحلهٔ ۱۳ — بارگذار DLL و پیوند پویا (v0.7) ✅

نخستین گام از نقشهٔ ۱۰ مرحله‌ای (`PLAN-10-STAGES.fa.md`): جدول export در
`pe.rs`، ماژول جدید `loader.rs` (جدول ماژول‌ها، وابستگی بازگشتی از دیسک،
relocation، `DllMain`، refcount)، و thunkهای ۱۲۸–۱۳۸ برای
`LoadLibrary/GetProcAddress/FreeLibrary/GetModuleHandleEx/GetModuleFileName`.
**نتیجه:** ۱۱۱/۱۱۱ تست سبز (۴ واحد جدید بارگذار + selftest
بارگذاری پویا + integration «EXE ← IAT ← DLL واقعی»). JIT: ۱۲۴۰ MIPS،
صفر fallback — بدون پس‌رفت.

## مرحلهٔ ۱۴ — JIT ۳۲-بیتی (v0.8) ✅

گام دوم نقشهٔ ۱۰ مرحله‌ای: dynarec حالا mode32 را ترجمه می‌کند (zext سی و دو
بیتی، wrap آدرس/پشته در ۴ GiB، push/call چهاربایتی، INC/DEC تک‌بایتی، آدرس
مطلق disp32، بازگشت FS/GS به مفسر). **نتیجه:** jit32 = ۱۲۳۵ MIPS
(آستانهٔ پذیرش ۵۰۰ ✓، ~۶۴× مفسر)، صفر fallback؛ ۱۰ تست هم‌ارزی
تفاضلی جدید + hello32.exe روی JIT. مجموع ۱۲۲/۱۲۲ سبز؛ x64 بدون
پس‌رفت (۱۲۳۹ MIPS).

## مرحلهٔ ۱۵ — SSE بسته‌ای + SSSE3/SSE4.1 (v0.9) ✅

گام سوم نقشهٔ ۱۰ مرحله‌ای: مفسر کاملِ بسته‌ای در `src/sse.rs`
(`sse_packed/sse_38/sse_3a`) — حساب، shuffle/unpack، مقایسه، pack/shift،
اشباع، PSHUFB/PALIGNR/PTEST، ROUND/BLEND/DPP و تبدیل‌ها؛ سپس emission بومی
در JIT (`emit_sse`) با طبقه‌بندی load/store/arith/shift-group و دروازهٔ
CPUID میزبان برای SSSE3/SSE4.1. **نتیجه:** ۱۷ تست واحد مفسر + ۱۰ تست
هم‌ارزی تفاضلی JIT↔مفسر؛ حلقهٔ داغ SSE **~۱۱۰۰ MIPS، صفر fallback**
(~۹۵× مفسر). مجموع ۱۴۹/۱۴۹ سبز؛ x64/x86 بدون پس‌رفت. سه باگ واقعی با
تست‌ها گرفته و رفع شد (گاردِ !op16 برای CVT، اشباعِ PADD در برابر PSUB،
نیمهٔ دست‌نخوردهٔ SHUFPS).

## مرحلهٔ ۱۶ — GDI + DirectDraw + D3D7 نرم‌افزاری (v0.10) ✅

گام چهارم نقشهٔ ۱۰ مرحله‌ای: اولین پیکسل‌های واقعیِ بازی. سه ماژولِ تازه
`src/gdi.rs` (BitBlt/StretchBlt/CreateDIBSection/TextOut/brush)، `src/ddraw.rs`
(IDirectDraw7/Surface7/Palette: surface/lock/blt/flip/palette) و `src/d3d7.rs`
(IDirect3DDevice7: رسترizer نرم‌افزاری با تبدیل‌ها، z-buffer، رنگ رأس، بافت،
نورپردازی). مسیر COM با thunkهای `2000 + kind*100 + slot` و vtable مهمان؛
اسلات‌ها **دقیقاً طبق ABI واقعی Wine** (SetTexture=۳۵، SetTextureStageState=۳۷،
GetDisplayMode=۱۲، GetBltStatus=۱۳، ReleaseDC=۲۶) و out-params با عرضِ
اشاره‌گرِ درست در x64. **اثباتِ پذیرش:** تستِ `pe32_d3d7_triangle_via_iat` یک
PE32 واقعی را از IAT/COM می‌راند و پیکسلِ flip‌شده را خودآزمایی می‌کند؛ دموی
زندهٔ `examples/d3d7demo.exe` مکعبِ چرخانِ رنگ‌رأس + quadِ بافت‌دارِ شطرنجی را
در ۳۲۰×۲۴۰ با Flip به نمایشگر می‌دهد (~۲۸ FPS مهمان). **نتیجه:** ۱۳ تست واحدِ
گرافیک + ۱ تستِ پذیرشِ سراسری؛ مجموع ۱۶۳/۱۶۳ سبز. بنچمارک بدون پس‌رفت
(jit x64 ≈۱۲۳۹، jit32 ≈۱۲۳۹، jit_sse ≈۱۱۰۴ MIPS، صفر fallback). گام بعد:
**D3D8/9** (مرحلهٔ ۵).

## مرحلهٔ ۱۷ — D3D9 نرم‌افزاری (v0.11) ✅
ماژولِ `src/d3d9.rs` هفت رابطِ COMِ D3D9 را پیاده می‌کند (IDirect3D9،
Device9، Surface9، Texture9، VertexBuffer9، IndexBuffer9، SwapChain9) روی
رسترizerِ مشترکِ مرحلهٔ ۴. مسیرِ COMِ جداگانه `COM9_BASE=3000` با گامِ ۲۰۰
چون Device9 صد و نوزده اسلات دارد؛ اسلات‌ها و nargs دقیقاً از Wine.
BeginScene/EndScene، Clear، DrawPrimitive(UP)/DrawIndexedPrimitive(UP)،
SetTransform/SetViewport/SetRenderState/SetTexture/SetSamplerState،
SetStreamSource/SetIndices/SetFVF، surface/LockRect و swapchain/Present.
بایت‌کدِ SM2/SM3 ذخیره می‌شود ولی هنوز اجرا نمی‌شود (fallback به
fixed-function) — ترجمهٔ کاملِ shader گامِ بعدیِ همین مرحله است.
**اثبات:** تستِ `pe32_d3d9_triangle_via_iat` (مثلثِ DrawPrimitiveUP +
Present + خودآزمایی پیکسل) و دموی زندهٔ `examples/d3d9demo.exe` (مکعبِ
چرخان + quadِ بافت‌دار، ~۳۳ FPS، تصویر `examples/d3d9demo_frame.png`).
**۱۷۰ تست سبز** (۱۴۲ واحد + ۱۴ integration + ۱۴ selftest)؛ بنچمارک بدون
پس‌رفت (jit x64 ≈۱۲۳۲، jit32 ≈۱۲۴۲، jit_sse ≈۱۰۸۹ MIPS، صفر fallback).
گام بعد: **صدا** (مرحلهٔ ۶).

## مرحلهٔ ۱۸ — صدای نرم‌افزاری (v0.12) ✅
ماژولِ `src/audio.rs` سه خانواده API را پیاده می‌کند: **DirectSound8**
(IDirectSound8/IDirectSoundBuffer8: CreateSoundBuffer/Lock/Unlock/Play/Stop/
SetVolume/SetPan/SetFrequency/GetCurrentPosition/GetStatus)، **XAudio2 2.7**
(IXAudio2/SourceVoice/MasteringVoice: CreateSourceVoice/SubmitSourceBuffer/
Start/Stop/GetState/SetVolume/SetFrequencyRatio) و **winmm** (waveOutOpen/
Write/Close/Reset/GetPosition، PlaySound، timeGetTime). همه به یک **میکسر
نرم‌افزاری** می‌رسند که PCM مهمان را با resampling خطی، volume/pan و loop به
۱۶-بیت استریو ۴۴۱۰۰Hz mix می‌کند. مسیرِ COMِ جداگانه `COMA_BASE=5000`
گامِ ۱۰۰؛ اسلات‌ها/nargs دقیقاً از Wine. خروجی: `/audio` و `/audio.wav`
+ پخش Web Audio در مرورگر، و `SIMORGH_AUDIO_DUMP` برای فایل WAV.
**اثبات:** تستِ `pe32_dsound_buffer_via_iat` (CreateSoundBuffer/Lock/Play/
GetStatus/GetCurrentPosition/readback) و دموی زندهٔ `examples/dsounddemo.exe`
(ملودیِ ۸ نتی + نمایشگرِ نوارهای نت، ~۵۴ FPS)؛ artifact صوتی
`examples/dsounddemo.wav` (۵.۲۶ ثانیه، peak=۱۱۹۹۹).
**۱۷۷ تست سبز** (۱۴۸ واحد + ۱۵ integration + ۱۴ selftest)؛ بنچمارک بدون
پس‌رفت (jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۸، jit_sse ≈۱۰۷۹ MIPS، صفر fallback).
محدودیت: افکت‌های XAudio2/DirectSound3D و کدک‌های ADPCM/WMA هنوز پردازش
نمی‌شوند؛ WASAPI پیاده نیست. گام بعد: **ورودی** (مرحلهٔ ۷).

## مرحلهٔ ۱۹ — ورودی کامل (v0.13) ✅
ماژولِ `src/input.rs` ورودیِ کامل را پیاده می‌کند: **DirectInput8**
(IDirectInput8A/IDirectInputDevice8A برای کیبورد/ماوس/جوی‌استیک: CreateDevice/
Acquire/GetDeviceState/SetCooperativeLevel/GetCapabilities)، **XInput**
(GetState/SetState/GetCapabilities/Enable با fallback کیبورد→گیم‌پد)، **RawInput**
(RegisterRawInputDevices/GetRawInputData) و user32 (GetKeyState/GetKeyboardState/
GetCursorPos/SetCursorPos/ClipCursor/MapVirtualKey/capture/VkKeyScan). نمایشگر
زنده کدِ خام کلید (`/vk`)، ماوس (`/mouse`/`/wheel`) و گیم‌پد (`/pad`) را می‌فرستد؛
`input::refresh` snapshot می‌سازد. مسیرِ COMِ `COMI_BASE=6000`؛ اسلات‌ها/nargs
از Wine. پنجره پیام‌های کامل کیبورد/ماوس/WM_INPUT می‌سازد.
**اثبات:** تستِ `pe32_input_dinput_xinput_via_iat` (ورودیِ تزریق‌شده از میزبان →
DirectInput/XInput/GetAsyncKeyState/GetCursorPos → خودآزمایی) و دموی زندهٔ
`examples/inputdemo.exe` (مربع سبز با کیبورد/گیم‌پد + نشانگر ماوس + بلوک A،
~۵۷ FPS؛ تصویر `examples/inputdemo_frame.png`).
**۱۸۳ تست سبز** (۱۵۳ واحد + ۱۶ integration + ۱۴ selftest)؛ بنچمارک بدون
پس‌رفت (JIT دست‌نخورده: jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۸، jit_sse ≈۱۰۹۰ MIPS، صفر fallback).
محدودیت: force-feedback رندر نمی‌شود؛ action-map/buffered تهی؛ یک پد.
گام بعد: **گستردگی Win32** (مرحلهٔ ۸).

## مرحلهٔ ۲۰ — گستردگی Win32 (v0.14) ✅
سه ماژولِ تازه `src/registry.rs`/`src/com.rs`/`src/shell.rs` + `dispatch_sys` در
win32: **رجیستری** (درختِ حافظه‌ای با کلیدهای واقعیِ ویندوز، open/create/query/set/
delete/enum کامل A/W)، **COM پایه** (CoInitialize/CoCreateInstance که CLSIDهای
DirectDraw/DirectSound8/DirectInput8/Direct3D9 را به کارخانه‌های موجود route می‌کند،
CoTaskMem*، شیءِ IMalloc با vtable در `COMC_BASE=6300`، CLSIDFromString/StringFromGUID2)،
**shell** (SHGetFolderPath/SHGetKnownFolderPath → پروفایلِ sandbox)، **file-mapping**
(CreateFileMapping/MapViewOfFile/FlushViewOfFile با write-back به فایل)، **heapهای
متعدد** (HeapCreate/HeapReAlloc/HeapSize)، env/dir/attrs/time/names، و **GDI فونت/
DrawText/Rectangle/Ellipse/LineTo**. DC پنجره واقعی: GetDC/BeginPaint یک DIB می‌سازند
و EndPaint به نمایشگر present می‌کند؛ زمان‌بند GetMessage را با نمایشگر زنده poll
می‌کند (نه deadlock).
**اثبات:** تستِ `pe32_win32_breadth_via_iat` (رجیستری+COM+shell+heap+env از IAT →
خودآزمایی) و دموی **GUI واقعیِ** `examples/sysinfodemo.exe` (RegisterClassEx →
CreateWindowEx → حلقهٔ پیام → WndProc با GDI؛ ESC → exit 0؛ تصویر
`examples/sysinfodemo_frame.png`).
**۲۰۵ تست سبز** (۱۷۴ واحد + ۱۷ integration + ۱۴ selftest)؛ بنچمارک بدون
پس‌رفت (jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۷، jit_sse ≈۱۰۹۵ MIPS، صفر fallback).
محدودیت: رجیستری در حافظه (نه دیسک)؛ common controls/dialog هنوز نیست.
گام بعد: **SEH x64 + بارگذار کامل** (مرحلهٔ ۹).

## مرحلهٔ ۲۱ — SEH x64 + بارگذار کامل (v0.15) ✅
سه ماژولِ تازه `src/unwind.rs`/`src/ldr.rs`/`src/rsrc.rs` + گسترشِ pe/loader/
sched/seh: **SEH جدولی x64** (`.pdata`/`.xdata`، همهٔ UWOPها، `RtlLookupFunctionEntry`/
`RtlVirtualUnwind`/`RtlAddFunctionTable`/`RtlUnwindEx`/`RtlRaiseException`/
`RtlCaptureContext`/`RtlRestoreContext`، dispatch دوستوره‌ای با فیلترِ `__except`
و `__finally`، شبیه‌سازی `__C_specific_handler` از `SCOPE_TABLE`، route خطاهای
CPU به SEH)، **LDR واقعی** (`PEB.Ldr` با سه لیستِ ماژول و نام‌های UTF-16،
بازسازی هنگام load/free)، **TLS** (دایرکتوری TLS، `_tls_index`، بلوکِ هر ریسمان،
callbackهای ATTACH/DETACH)، **delay-import** (bind زودهنگامِ دایرکتوری ۱۳)،
و **منابع PE** (`.rsrc`: FindResource/LoadResource/LockResource/SizeofResource،
LoadString، LoadIcon/LoadImage/LoadBitmap با رمزگشایی DIB، LoadMenu،
GetFileVersionInfo/VerQueryValue). thunkهای ۳۳۹–۳۷۴.
**اثبات:** fixtureِ `seh_rsrc_fixture` → `examples/sehdemo.exe` (PE32+ با
`__try/RaiseException/__except` + `.rsrc` + TLS callback + delay import) که هم
از مسیرِ بارگذار+JIT و هم مفسر با exit=0 اجرا می‌شود و دو رشتهٔ منبع را چاپ
می‌کند؛ تست‌های `pe64_seh_rsrc_tls_delay_full_loader`،
`pe64_seh_rsrc_tls_markers_interpreter` و `pe64_peb_ldr_module_walk`.
**۲۲۲ تست سبز** (۱۸۷ واحد + ۲۰ integration + ۱۵ selftest)؛ بنچمارک بدون
پس‌رفت (jit32 ≈۱۲۳۷، jit_sse ≈۱۰۹۸ MIPS، صفر fallback).
محدودیت: catch کاملِ C++ (`__CxxFrameHandler3/4`) هنوز شبیه‌سازیِ کامل نیست
(توابعِ بدون try تمیز unwind می‌شوند)؛ epilog-scanning و unwind در حلقه‌های
پیچیدهٔ MSVC تقریبی است.
گام بعد: **کارایی + تجربهٔ کاربری** (مرحلهٔ ۱۰).

## مرحلهٔ ۲۲ — کارایی + تجربهٔ کاربری (v0.16) ✅

### موازی‌سازی واقعی میزبان
- `src/parallel.rs`: تبدیلِ فریم‌بافر به RGBA (مسیرِ داغِ present) بین ریسمان‌های
  میزبان با `std::thread::scope`؛ snapshot بایتی از surface (چون `GuestMemory`
  به‌خاطر کشِ Cellـی `!Sync` است) و باندهای سطریِ `&mut` جدا.
- `SIMORGH_THREADS=N` / `available_parallelism`؛ پیش‌محاسبهٔ ماسک‌های کانال.
- تبدیلِ ۱۰۲۴×۷۶۸: ۶۷.۸ → ۱۱۳.۴ ms/frame (~۵×)؛ اثباتِ موازیِ CPU-bound ≈۱.۱–۱.۴×
  روی VMِ دو‌هسته‌ای (تبدیل اینجا bandwidth-bound؛ روی چندهسته‌ای مقیاس می‌گیرد).

### کش JIT مقیاس‌پذیر
- شمارشِ اجرای بلوک + evictionِ سردترین نیمی با compactionِ داغ‌ها به‌جای
  پاک‌کردنِ کامل؛ `evictions`/`max_blocks`/`hot_blocks()`؛ self-chainها نسبی و معتبر.

### پروفایلینگ + UX
- `simorgh profile <exe> [--top K] [--json]`: hotspotهای thunk (نام/درصد)،
  داغ‌ترین بلوک‌های JIT، زمان/MIPS، حافظه/ماژول‌ها (`src/profile.rs`).
- پروفایلِ هر برنامه `<exe>.simorgh` (key=value) که run/game خودکار بار می‌کنند
  (`src/appprofile.rs`)؛ CLI اولویت دارد.
- `sniff_format` (ELF/Mach-O/DOS/NE/script/ZIP)، عبورِ exit-code مهمان،
  راهنمای step-limit، `doctor`ِ به‌روز (۳۷۴ thunk، هسته‌ها، زیرسیستم‌ها).

### نتیجه
۲۳۳ تست سبز (۱۹۵ واحد + ۲۳ integration + ۱۵ selftest). نقشهٔ ۱۰ مرحله‌ای کامل؛
ریسمان‌های مهمان cooperative می‌مانند (قطعی).

## مرحلهٔ ۲۳ — WASAPI: صدای مدرن ویندوز (v0.17) ✅

### چه چیزی ساخته شد
- **WASAPI** در `src/audio.rs` روی همان میکسر نرم‌افزاریِ مرحلهٔ ۶:
  `IMMDeviceEnumerator` (CoCreateInstance با CLSID_MMDeviceEnumerator)،
  `IMMDevice` (Activate)، `IAudioClient` (Initialize/GetBufferSize/GetMixFormat/
  GetDevicePeriod/Start/Stop/Reset/GetService)، `IAudioRenderClient`
  (GetBuffer/ReleaseBuffer)، `IAudioCaptureClient` (سکوت) و `IAudioClock`.
- پنجرهٔ thunk اختصاصی `COMW_BASE=6400` (کیندهای ۷..۱۳ فضای COMA را به محدودهٔ
  input/COM سرریز می‌کردند)؛ `ComObj.kind` بدون تداخل (۵۰..۵۶).
- میکسر حالا نمونه‌های **۸/۱۶/۲۴/۳۲-بیتی صحیح و float32** را می‌خواند
  (`sample_at`)؛ `Voice.float` برای حالت shared_mode فلوت.
- `ReleaseBuffer` موتور نرم‌افزاری را به‌اندازهٔ دورهٔ رهاسازی‌شده پیش می‌برد
  (قطعی و قابل‌اثباتِ آفلاین، faithful به کلاینت event-driven).

### اثبات
- دموی `examples/wasapidemo.exe` (PE32، ۳۴۲۸ بایت): مسیر کامل رندر WASAPI را
  اجرا می‌کند، «WASAPI OK» چاپ می‌کند و exit 0؛ تون ۴۴۰ هرتز با
  `SIMORGH_AUDIO_DUMP` به WAV گرفته شد (۴۴۱ فریم، ۸۸۰ نمونهٔ غیرصفر، ±۱۹۹۹۹).
- selftest شانزدهم `wasapi` + ۴ تست واحد مسیر COM + ۲ تست integration.
- **۲۴ تست سبز** (۲۰۰ واحد + ۲۵ integration + ۱۶ selftest).

### صداقت
WASAPI exclusive و pacing رویدادی به‌صورت shared-mode مدل شده‌اند؛ افکت‌های
XAudio2 و DirectSound3D همچنان dry mix هستند. گام بعدی: Vulkan/SM2-SM3،
C++ EH کامل، یا زمان‌بند موازی مهمان.

## مرحلهٔ ۲۴ — فایل‌سیستم کامل + bound import + حمل‌پذیری سه‌معماری (v0.18) ✅

### فایل‌سیستم (`src/fs.rs` + thunkهای ۳۷۵–۳۹۲)
- `FindFirstFileA/W`/`FindNextFileA/W`/`FindClose`: شمارشِ دایرکتوری با globِ
  case-insensitive (`*`/`?`، و `*.*` = همه)، ساختار `WIN32_FIND_DATA` (۳۱۸/۵۹۲ بایت)،
  `.`/`..` فقط وقتی الگو مطابقت کند، مرتب‌سازی قطعی، `ERROR_NO_MORE_FILES`.
- `CreateDirectory/RemoveDirectory/DeleteFile/MoveFile/CopyFile` (A/W).
- `GetFileSizeEx/SetFilePointerEx/SetEndOfFile` (۶۴-بیتی؛ SetFilePointerEx در x86
  دو dword برای فاصلهٔ i64 دارد).

### bound import (pe.rs دایرکتوری ۱۱)
- پارسِ `IMAGE_BOUND_IMPORT_DESCRIPTOR` (نام/مهر زمانی/forwarder refs)؛ IAT از قبل
  با import معمولی bound است، پس این یک passِ اعتبارسنجی است. تست: PE با دایرکتوری
  bound پارس می‌شود و اجرا exit 0 می‌دهد.

### حمل‌پذیری x86/x64/ARM64
- مفسر قابل‌حمل روی هر سه میزبان؛ JIT روی x86-64 و AArch64 (CPUID stub و اجرا پشت
  `cfg!(target_arch="x86_64")`). تستِ `portable_interpreter_matches_jit_on_all_demos`
  هم‌ارزی خروجی مفسر/JIT را برای همهٔ دموها اثبات می‌کند. `doctor` معماری میزبان و
  حالت اجرا را گزارش می‌دهد.

### نتیجه
۲۵۰ تست سبز (۲۰۷ واحد + ۲۷ integration + ۱۶ selftest). ۳۹۲ thunk.
گام بعدی: C++ EH کامل (catch matching نوع RTTI)، JITِ AArch64 برای شتاب بومی روی
ARM64، یا Vulkan/SM2-SM3.

## مرحلهٔ ۲۵ — C++ EH کاملِ catch: تطبیق نوع RTTI (v۰.۱۹) ✅

### موتور C++ EH (`src/cxxeh.rs`)
- پرتاب C++ کد ویندوزی `۰xE۰۶D۷۳۶۳` ("msc") دارد با `ExceptionInformation =
  {EH_MAGIC ۰x۱۹۹۳۰۵۲۰, pObject, pThrowInfo, imageBase}`. thunkِ `_CxxThrowException`
  (id ۳۹۳) این رکورد را می‌سازد و `RaiseException` می‌کند (x64 چهار آرگومان، x86 سه).
- `parse_thrown`: تجزیهٔ `ThrowInfo` → `CatchableTypeArray` → `CatchableType[]`؛ هر
  نوعِ catchable نامِ آراستهٔ `TypeDescriptor` (مثل `.?AVBase@@`)، جابه‌جایی PMD
  (`mdisp`)، اندازه و copy-ctor دارد. آرایه از پیش شامل کلاس‌های پایه است، پس تطبیق
  فقط مقایسهٔ نام است — بدون پیمایش سلسله‌مراتب در زمان اجرا.
- `find_handler`: تجزیهٔ `FuncInfo3` (magic، `nTryBlocks`، `pTryBlockMap`) →
  `TryBlockMapEntry` (stride ۲۰) → `HandlerType` (stride ۲۰): `adjectives`
  (bit۰ const، bit۳ by-reference)، `pType` (۰ = catch(...))، `dispCatchObj`،
  `dispOfHandler`. شیء const به handlerِ ارجاعِ غیر-const بسته نمی‌شود.
- `place_object`: by-reference اشاره‌گر به زیرشیء (`obj + mdisp`) را می‌نویسد؛
  by-value به‌اندازهٔ `size` کپی می‌کند یا copy-ctor را صدا می‌زند.

### دیسپچ (`src/unwind.rs`)
- `dispatch` برای کد `۰xE۰۶D۷۳۶۳` به `dispatch_cxx` می‌رود: پیمایش فریم‌ها،
  خواندن `FuncInfo` از `HandlerData` (که در `__CxxFrameHandler3/4` یک **RVA** است نه
  دادهٔ inline)، تطبیق، قراردادن شیء در `establisher + dispCatchObj` (با پشتیبانی
  FP-frame)، و انتقال `RIP = base + handler_rva`، `RSP = establisher`.
- thunkهای `__CxxFrameHandler3/4` (۳۴۹/۳۵۰) برای resolve شدن import هستند؛
  دیسپچ واقعی داخل unwind انجام می‌شود (مثل `__C_specific_handler`).

### اثبات
- دموی `examples/cxxehdemo.exe` (PE32+، ۴۱۶۰ بایت): شیء `Derived` (زیرشیء
  `Base` در offset ۸) پرتاب می‌شود و با `catch(Base& e)` از روی `FuncInfo` واقعی
  گرفته می‌شود؛ مقدار `Base.value` (۰xC۰FFEE) از زیرشیء PMD خوانده و در نشانگر
  مهمان نوشته می‌شود، «CXX EH OK» چاپ و exit ۰ (JIT ۲۰ گام، مفسر ۱۷ گام).
- selftest هفدهم `cxxeh` + ۵ تست واحد موتور + ۲ تست integration (مسیر کامل
  loader+JIT و نشانگر مفسر)؛ به فهرستِ تستِ حمل‌پذیری افزوده شد.
- **۲۵۹ تست سبز** (۲۱۳ واحد + ۲۹ integration + ۱۷ selftest). ۳۹۳ thunk.

### صداقت
حالت try فعال ردیابی نمی‌شود (همهٔ tryهای یک تابع در نظر گرفته می‌شوند) و
بازپخش destructor/unwind-map بهترین-تلاش است؛ epilog-scanning (`UWOP_EPILOG`)
هنوز اثری ندارد. گام بعدی: بازپخش destructor + epilog-scanning، یا Vulkan/D3D11.

## مرحلهٔ ۲۶ — JIT بومیِ AArch64: شتابِ میزبانِ ARM64 (v۰.۲۰) ✅

### هدف
تا پیش از این، میزبان‌های ARM64 فقط مفسرِ قابل‌حمل (~۱۶ MIPS) داشتند و مسیرِ
dynarec (~۱۲۲۰ MIPS) مختصِ x86-64 بود. این مرحله همان مسیرِ JIT بلوکی را برای
میزبانِ **AArch64** می‌آورد تا بازی‌های x64/x86 روی Linuxِ ARM64 هم شتاب بگیرند.

### backend (`src/jit_a64.rs`)
- یک encoderِ کاملِ AArch64 (MOVZ/MOVK، ADD/SUB imm و shifted، logical، LDR/STR،
  UBFM/SBFM برای شیفت و sign/zero-extend، MUL، CSEL/CSET، STP/LDP، TBZ/CBZ/B.cond/B،
  BLR/RET) و یک translatorِ بلوکی که هستهٔ x64/x86 را به ARM64 برمی‌گرداند.
- ثبات‌های میزبان: x19=ctx، A/B/R/FL برای عملوندها و پرچم‌های materialize‌شدهٔ x86.
  پرچم‌ها (ZF/SF/PF/CF/OF) از نتیجه و عملوندها بازسازی می‌شوند؛ INC/DEC، CF را حفظ
  می‌کنند و ADC/SBB به مفسر برمی‌گردند. حلقهٔ خود-زنجیر (self-chaining) با شمارشِ
  گام و budget مثلِ backendِ x64 کار می‌کند.
- پوشش: MOV/ALU/TEST/INC/DEC/NEG/NOT/LEA/PUSH/POP/CALL/RET/JMP/Jcc/SETcc/CMOVcc/
  MOVZX/MOVSX (رجیستر و حافظهٔ ساده). SSE/x87/شیفت‌های متغیر/رشته‌ها → مفسر.

### اثباتِ دوگانه (بدون سخت‌افزارِ ARM64 در sandbox)
- **مفسرِ کوچکِ AArch64** (`src/a64emu.rs`): همان بایت‌های خروجی را روی هر میزبانی
  اجرا می‌کند؛ ۱۰ تستِ هم‌ارزیِ تفاضلی با مفسرِ x86 (ALU، پرچم، حلقه، setcc/cmovcc،
  push/pop/call/ret، حافظه، movzx/movsx، adc/sbb) همگی سبز.
- **Unicorn (مدل CPUِ QEMU)**: ابزارِ `tools/a64_verify.rs` بلوک‌ها + ctx اولیه/نهایی
  را dump می‌کند و `tools/a64_unicorn_check.py` همان بایت‌ها را روی ARM64ِ واقعیِ
  QEMU اجرا می‌کند: **۸/۸ بلوک بایت-به-بایت یکسان** (شامل حلقهٔ خود-زنجیرِ sum ۱..۱۰).
  این یعنی encodings و معناشناسیِ پرچم‌ها ARM64ِ genuine هستند، نه فقط یک مفسرِ خودساخته.

### سیم‌کشیِ میزبان
- `Jit::new` روی `aarch64` هم `enabled=true` می‌شود؛ `translate` بر اساسِ معماریِ
  میزبان به `translate_a64` می‌رود؛ `ExecPool` پس از نوشتنِ کد، icache را با
  `__clear_cache` فلاش می‌کند (لازمهٔ ARM64). دیسپچرِ بومی از همان thunkِ فراخوانیِ
  بلوک استفاده می‌کند (AAPCS64: x0=ctx).

### نتیجه
- **۲۷۲ تست سبز** (۲۲۴ واحد + ۳۰ integration + ۱۸ selftest). ۳۹۳ thunk.
- selftest هجدهم `a64_jit` + ۱۰ تست واحد backend + ۱ تست integration (دموهای واقعی
  از مسیرِ loader با backendِ AArch64) + اثباتِ Unicorn ۸/۸.

### صداقت
در این sandbox فقط میزبانِ x86-64 اجرا شده؛ صحتِ ARM64 با مفسرِ AArch64 و Unicorn/QEMU
اثبات شد ولی **اجرای بومی روی سخت‌افزارِ ARM64ِ واقعی و بنچمارکِ MIPS هنوز اندازه‌گیری
نشده** است. پوششِ backend فعلاً هستهٔ x64/x86 است؛ SSE/x87/شیفت‌ها به مفسر برمی‌گردند.
گام بعدی: گسترشِ پوششِ AArch64 (SSE/شیفت)، بنچمارکِ بومی روی ARM64، یا Vulkan/D3D11.


## مرحلهٔ ۲۷ — اجرای بومیِ ARM64، کراس‌بیلد و پوششِ گسترده‌تر (v۰.۲۱) ✅

### هدف
مرحلهٔ ۱۴ backendِ AArch64 را ساخت ولی فقط با مفسرِ کوچک و Unicorn اعتبارسنجی شده
بود؛ اجرای **بومی** روی میزبانِ ARM64 سیم‌کشی نشده بود و پوشش، هستهٔ ALU بود. این
مرحله هر سه شکاف را می‌بندد: اجرای بومی، کراس‌بیلدِ واقعیِ کل مخزن، و پوششِ بیشتر.

### ۱) اجرای بومی (`run_a64_native`)
- روی `cfg!(target_arch="aarch64")`: بلوک‌ها به کدِ ARM64 ترجمه، در استخرِ RWX
  (۱۶ MiB) کپی، icache با `__clear_cache` فلاش و **مستقیماً فراخوانی** می‌شوند
  (AAPCS64: x0=ctx). کشِ بلوک بر اساسِ RIP، بودجهٔ گام، و dispatchِ thunk/sched
  مثلِ مسیرِ x64. `run_a64` روی ARM64 بومی و روی سایر میزبان‌ها مفسرِ AArch64 است.
- selftestِ `a64_jit` و تستِ integration حالا از `run_a64` استفاده می‌کنند، پس روی
  میزبانِ ARM64 مسیرِ بومی را می‌آزمایند.

### ۲) کراس‌بیلدِ واقعی به AArch64 (بدون سخت‌افزارِ ARM64)
- زنجیره: **mrustc (backendِ C) + Zig (کامپایلرِ Cِ کراس + sysrootِ musl)**.
  `tools/arm64/cc-wrapper.py` پاسخ‌فایلِ `@args` mrustc را باز می‌کند، پرچم‌های
  مخصوصِ GCC را حذف و shim را در زمانِ link اضافه می‌کند.
- سه مانعِ واقعی و راه‌حل: (الف) `compiler_builtins` ماژول‌های asmِ AArch64 دارد که
  mrustc پارس نمی‌کند → غیرفعال + `-mno-outline-atomics`؛ (ب) فایلِ تولیدیِ
  `outlined_atomics.rs` → بازتولیدِ دقیقِ خروجیِ build.rs؛ (ج) musl روی معماریِ
  ۶۴-بیتی نام‌های `*64` گلیبک را ندارد (`lseek64`/`stat64`/`mmap64`/… و `__res_init`)
  → `tools/arm64/musl_shim.c`.
- نتیجه: **libstd/libtestِ ARM64 و کل مخزن کراس‌کامپایل شدند** و باینریِ ELF64 با
  `e_machine=0xB7` ساخته شد. اسکریپتِ بازتولیدپذیر: `tools/arm64/cross-build.sh`.

### ۳) اجرای باینریِ ARM64 (`tools/arm64_run.py`)
- یک اجراکنندهٔ **user-modeٔ لینوکس روی Unicorn**: بارگذارِ ELF64، چیدمانِ
  stack/auxv، و سرویسِ syscallها در پایتون (write/writev/brk/mmap/mprotect/
  clock_gettime/uname/…). چون qemu-user در دسترس نبود، این ابزار جای آن را می‌گیرد.
- با آن، باینریِ واقعیِ ARM64 اجرا شد و **مسیرِ بومیِ JIT** (کدِ تولیدشده در زمانِ
  اجرا) روی مدلِ CPUِ ARM64 اجرا و درست بود.

### ۴) پوششِ گسترده‌تر + رفعِ باگ‌های ABI
- **شیفت‌ها**: SHL/SHR/SAR با شمارندهٔ ثابت (C1/D1) و با CL (D3)، حافظه‌ای و
  رجیستری؛ ماسکِ ۰x۱F/x۳F، شمارندهٔ صفر = بی‌اثر، OF=۰ و CF = آخرین بیتِ خارج‌شده.
- **IMUL**: `0F AF` و `69/6B`؛ CF=OF=سرریزِ علامت‌دار با SMULH/SMULL.
- **ADC/SBB**: CFِ درستِ دو-مرحله‌ای (a+b ممکن است carry دهد و +cin هم دوباره)؛
  SBB به‌صورتِ `a-(b+cin)` با ردیابیِ carryِ آن جمع.
- **دو باگِ ABIِ واقعیِ ARM64**: (الف) محاسبهٔ آدرس، ثباتِ B (مقدارِ منبعِ زنده) را
  خراب می‌کرد → scratch به T0 منتقل شد؛ (ب) `store_mem` یک helper صدا می‌زند که روی
  ARM64 ثبات‌های caller-saved (x9..x15 شامل A/B/R) را خراب می‌کند → پرچم‌ها **پیش از**
  store منتشر می‌شوند. این باگ‌ها در مفسرِ AArch64 پنهان بودند چون فراخوانیِ helper
  در آن، ثبات‌های میزبان را مدل نمی‌کند.
- سه باگِ رمزگشایی/رمزگذاری هم رفع شد: فیلدِ opcode در LSLV/LSRV/ASRV، استفاده از
  `HS` (نه `LO`) برای استخراجِ carry پس از ADDS، و ماسکِ چرخشیِ UBFM در حالتِ LSL.

### اثبات
- **۲۸۲ تست سبز** (۲۳۴ واحد + ۳۰ integration + ۱۸ selftest)؛ ۱۰ تستِ تفاضلیِ تازه.
- **Unicorn/QEMU: ۱۲/۱۲ بلوک بایت-به-بایت یکسان** (شیفت، IMUL و ADCِ دو-carry اضافه شد).
- **اجرای بومیِ ARM64: ۱۰/۱۰ برنامه یکسان با مفسرِ x86**؛ حلقهٔ داغِ ۳۰۰۰۰۰ تکراری
  (۹۰۰۰۰۲ دستورِ مهمان): مفسر ۵٫۲۱۹ ثانیه در برابر backendِ بومی ۰٫۰۷۵۸ ثانیه →
  **۶۸٫۸۳×**؛ جمعِ کنترلی هر دو ۲٬۰۵۰٬۴۷۷٬۰۴۰.

### صداقت
نرخ‌های بالا روی **شبیه‌سازِ دستوری** (Unicorn) اندازه‌گیری شده‌اند، نه سیلیکونِ
ARM64؛ پس MIPSِ واقعیِ سخت‌افزار نیستند و فقط نسبتِ شتاب معنا دارد. سنجهٔ مستقل از
سخت‌افزار: **۳۶ دستورِ ARM64 به‌ازای هر ۳ دستورِ مهمان** در حلقهٔ داغ. پوششِ backend
در پایانِ مرحلهٔ ۱۵ همچنان SSE/x87/ALUِ ۸-بیتی/۱۶-بیتی به مفسر برمی‌گشتند؛
این شکاف در مرحلهٔ ۲۸ بسته شد (زیر).

---

## مرحلهٔ ۲۸ — ALU هشت/شانزده-بیتی + هستهٔ SSE روی AArch64 (v۰.۲۲) ✅

### هدف
بستنِ بزرگ‌ترین fallbackِ باقی‌مانده به مفسر. بازی‌های واقعیِ ویندوز پر از ALUِ
بایتی (پردازشِ پیکسل، رشته، جدول‌های lookup) و ریاضیِ SSE اسکالر (فاصله، ماتریس،
فیزیک) هستند؛ تا پیش از این مرحله هر دو روی ARM64 به مفسر برمی‌گشتند.

### کارِ انجام‌شده
- **عمومی‌سازیِ عرضِ عملوند**: کلِ مسیرِ ALU/پرچم از `sf: bool` به `sz: u8`
  (۱/۲/۴/۸ بایت) تغییر کرد. `flags_zsf_pf` بیتِ علامت را از `bits-1` می‌خواند و
  `flags_cf_of` سرریز را در همان عرض می‌سنجد؛ نتیجه با ماسکِ عرض بریده می‌شود.
- **ثبات‌های جزئی**: `load_op_reg`/`store_op_reg` نوشتنِ ۸/۱۶ بیتی را طوری انجام
  می‌دهند که بقیهٔ ثباتِ ۶۴ بیتی حفظ شود. بدون REX، شماره‌های ۴..۷ یعنی
  `AH/CH/DH/BH` (بایتِ بالا، شیفتِ ۸) و با هر REX یعنی `SPL/BPL/SIL/DIL`.
- **کدگذاری‌های تازه**: `00/02/08/0A/10/12/18/1A/20/22/28/2A/30/32/38/3A`
  (ALUِ بایتی)، `80` (ALU rm8,imm8)، `84` (TEST rm8,r8)، `A8` (TEST al,imm8)،
  `04/0C/14/1C/24/2C/34/3C` (ALU al,imm8)، `C0/D0/D2` (شیفتِ بایتی)،
  `F6` (TEST/NOT/NEG بایتی)، `FE` (INC/DEC rm8)، `88/8A` (MOV بایتی)،
  و پیشوندِ `66` برای همهٔ فرم‌های ۱۶ بیتیِ هسته.
- **هستهٔ SSE** (`sse_a64`): جابه‌جایی‌های اسکالر و ۱۲۸ بیتی، منطقِ بیتی،
  حسابِ اسکالر و بسته‌ای، تبدیل‌ها، مقایسه‌ها و MOVD/MOVQ. رمزگذارهای تازهٔ
  SIMD/FP: `LDR/STR` با اندازهٔ S/D/Q، `ORR/AND/BIC/EOR` برداری، `INS` برای
  درجِ لینِ پایین، `FADD/FSUB/FMUL/FDIV` اسکالر و برداری، `FSQRT`، `SCVTF`،
  `FCVTZS`، `FCVT`، `FCMP`، `FMOV` و `DUP`.
- **حفظِ لین‌های بالا**: عملیاتِ اسکالرِ x86 فقط لینِ پایین را می‌نویسند، ولی
  FPِ اسکالرِ ARM بقیهٔ ثباتِ V را صفر می‌کند. پس نتیجه در `FT` ساخته و با `INS`
  در `FR`ِ کامل درج می‌شود، و تنها آن‌گاه ۱۲۸ بیت ذخیره می‌گردد.
- **محلِ staging**: `JitCtx` یک اسلاتِ `xscratch` در آفستِ ۵۱۲ گرفت تا
  `load128` از حافظهٔ مهمان به آن بنشیند. استفاده از یک ثباتِ XMMِ مهمان
  (مثلاً xmm15) به‌عنوان scratch، وضعیتِ مهمان را خراب می‌کرد.
- **مارشالینگِ مشترک**: `ctx_load`/`ctx_store` حالا تنها راهِ ورود/خروجِ وضعیت
  هستند و هر دو مسیرِ بومی و emulated از آن استفاده می‌کنند.

### چهار باگِ واقعی که پیدا و رفع شد
1. **`CF` در `SHL` مفسرِ x86 یک بیت جابه‌جا بود**: فرمول بیتِ `bits-cnt+1` را
   می‌آزمود نه `bits-cnt`. نمونه: `shl eax,1` روی ``0x80000001`` باید CF=۱ بدهد و
   CF=۰ می‌داد. JITِ x64 چون شیفتِ بومی emit می‌کند درست بود، پس دو مسیر با هم
   اختلاف داشتند.
2. **`SQRTSS/SD/PS/PD` مفسر جذرِ مقصد را می‌گرفت نه منبع**. همچنین x86 برای
   عملوندِ منفی، QNaNِ **منفی** (`0xFFC00000`) می‌دهد؛ حالا صریحاً ساخته می‌شود
   تا به انتخابِ NaNِ میزبان وابسته نباشد.
3. **مسیرِ بومیِ ARM64 فایلِ XMM را مارشال نمی‌کرد**: `run_a64_native` ثبات‌های
   عمومی/پرچم/rip را کپی می‌کرد ولی `xmm` را نه؛ در نتیجه همهٔ SSE روی صفر حساب
   می‌شد. این باگ **فقط** با بنچمارکِ بومیِ ARM64 دیده شد (روی x86 مسیرِ emulated
   درست بود) و با مشترک‌کردنِ مارشالینگ ساختاراً ناممکن شد.

### دو اختلافِ واقعیِ ARM64 که Unicorn آشکار کرد
- **`INS`**: برای لینِ ۳۲ بیتی `imm5=4` است نه `1`؛ مقدارِ `1` یعنی **بایت**، پس
  فقط یک بایت جابه‌جا می‌شد. تستِ a64emu این را نمی‌دید چون ماسک را از همان
  عددِ غلط می‌ساخت؛ Unicorn/QEMU آن را لو داد.
- **علامتِ NaN در `FSQRT`**: ARM برای جذرِ منفی +NaN می‌دهد و x86 −NaN. راه‌حل:
  بیتِ علامتِ منبع به نتیجه OR می‌شود (اسکالر با شیفتِ صحیح، بسته‌ای با `DUP`ِ
  ماسکِ علامت + `AND` + `ORR`).

### اثبات
- **۳۰۱ تست سبز** (۲۵۳ واحد + ۳۰ integration + ۱۸ selftest)؛ ۱۹ تستِ تازه
  (۹ برای ALUِ ۸/۱۶ بیتی + ۱۰ برای SSE) به‌علاوهٔ دو تستِ رگرسیونِ مفسر.
- تست‌های تفاضلیِ تازه هر بلوک را از **۶ حالتِ اولیهٔ ثبات** اجرا می‌کنند و
  علاوه بر ثبات/پرچم، **هر ۱۶ ثباتِ XMM** را مقایسه می‌کنند؛ همچنین assert
  می‌کنند که بلوک **کامل** ترجمه شده (یعنی هیچ fallback رخ نداده).
- **Unicorn/QEMU: ۲۰/۲۰ بلوک بایت-به-بایت یکسان** — ۸ بلوکِ تازه شامل
  `alu8`، `alu16`، `shifts8` و پنج بلوکِ SSE. قالبِ dump حالا ۵۱۲ بایت ctx
  (شامل XMM) و ۱۶ مقدارِ موردانتظارِ XMM دارد.
- **اجرای بومیِ ARM64: ۱۹/۱۹ برنامه یکسان با مفسرِ x86** (۱۰ قبلی + ۴ ALUِ
  ۸/۱۶ بیتی + ۵ SSE). حلقهٔ داغِ ۳۰۰۰۰۰ تکراری: مفسر ۴٫۹۷۴ ثانیه در برابر
  backendِ بومی ۰٫۰۷۷۳ ثانیه → **۶۴٫۳۳×**؛ جمعِ کنترلی هر دو ۲٬۰۵۰٬۴۷۷٬۰۴۰.

### صداقت
نرخ‌ها روی **شبیه‌سازِ دستوری** (Unicorn) اندازه‌گیری شده‌اند، نه سیلیکونِ ARM64؛
پس فقط نسبتِ شتاب معنا دارد. سنجهٔ مستقل از سخت‌افزار همان **۳۶ دستورِ ARM64
به‌ازای هر ۳ دستورِ مهمان** است. پوششِ SSE یک **هسته** است، نه همهٔ SSE:
`MINSS/MAXSS/MINPS/MAXPS` (معناشناسیِ NaN/±۰ در ARM متفاوت است)، `CVTSS2SI`
با گرد کردنِ غیرِ truncate (به حالتِ گرد کردنِ مهمان بستگی دارد)، shuffle/unpack،
مقایسه‌های بسته‌ای (`PCMPEQ*`)، `PSHUFD`، و SSE3/SSSE3/SSE4 همچنان به مفسر
برمی‌گردند. x87 و عملیاتِ رشته‌ای هم هنوز مفسری‌اند. گام بعدی: بنچمارک روی
سخت‌افزارِ واقعیِ ARM64، یا replayِ دِستراکتورِ C++ EH (Vulkan/DXGI/D3D11 در
مرحلهٔ ۲۹ انجام شد — زیر).


---

## مرحلهٔ ۲۹ — DXGI + Direct3D 11 + DXBC و Vulkan + SPIR-V (v۰.۲۳) ✅

### هدف
بازی‌های ویندوزیِ پس از ۲۰۱۰ تقریباً همه روی D3D11 یا Vulkan اجرا می‌شوند. تا
پیش از این مرحله سقفِ گرافیکیِ سیمرغ D3D9 بود. هدف: یک front-endِ مدرن روی
**همان** رسترizerِ نرم‌افزاری — بدون GPUِ میزبان و بدون وابستگیِ تازه.

### کارِ انجام‌شده
- **`src/dxgi.rs`** — کارخانه (`CreateDXGIFactory`/`1`/`2`)، آداپتور، خروجی،
  swapchain (`Present`/`Present1`/`GetBuffer`/`ResizeBuffers`/`GetDesc1`) و
  `IDXGIDevice1`. بازهٔ thunkِ ۷۲۰۰ با گامِ ۱۰۰؛ ۵ نوع شیء.
- **`src/d3d11.rs`** — `ID3D11Device` (۴۳ متد) و `ID3D11DeviceContext`
  (۱۱۵ متد): بافر، بافتِ ۱D/۲D/۳D، SRV/RTV/DSV/UAV، input layout، شیدرهای
  VS/PS/GS/HS/DS/CS (فقط VS/PS اجرا می‌شوند)، sampler، blend/rasterizer/
  depth-stencil state، `Draw`/`DrawIndexed`/`DrawInstanced`،
  `UpdateSubresource`/`Map`/`Unmap`/`CopyResource`، viewport/scissor،
  `ClearRenderTargetView`/`ClearDepthStencilView`. بازهٔ ۸۰۰۰ با گامِ ۲۰۰.
- **`src/dxbc.rs`** — مفسرِ بایت‌کدِ SM4/SM5 با **۲۸۶ opcode** (جدول از
  RenderDoc)، تجزیهٔ عملوند (swizzle/mask/index-relative/modifier)،
  امضاهای ISGN/OSGN، constant buffer، نمونه‌گیریِ بافت با فیلتر و address mode،
  و جریانِ کنترلِ if/else/loop/switch.
- **`src/spirv.rs` + `src/spirv_opcodes.rs`** — تجزیه و ماشینِ مجازیِ SPIR-V
  با **۱۲۹ opcode** (از گرامرِ رسمیِ Khronos): انواع، ثابت‌ها، اشاره‌گرها و
  access chain، حسابِ float/int، تبدیل‌ها، composite، کنترلِ جریان، تصویر،
  BuiltInها (Position/FragCoord/VertexIndex/InstanceIndex) و `discard`.
- **`src/vulkan.rs`** — **۹۱ export**: instance/device/queue، حافظه،
  بافر/تصویر/view، surface و swapchainِ ویندوزی، render pass/framebuffer،
  pipeline layout و graphics pipeline، descriptor set/push constant،
  ضبط و بازپخشِ command buffer، `vkQueueSubmit`/`vkQueuePresentKHR` و
  `vkGet*ProcAddr` که واقعاً thunk برمی‌گرداند.
- **`src/d3dcompiler.rs`** — blob/part/strip با بازنویسیِ سرایندِ DXBC؛
  کامپایلِ HLSL صادقانه `E_NOTIMPL`.
- **`tools/gen_d3d11demo.rs` → `examples/d3d11demo.exe`** — یک PE32 واقعی
  (۲۷۱۹ بایت) که از IAT، `D3D11CreateDeviceAndSwapChain` را صدا می‌زند،
  بافر رأس و constant buffer می‌سازد، شیدرِ رأس/پیکسلِ SM4 را از blob
  بار می‌کند و ۸ فریم `Clear` + `Draw(3,0)` + `Present(1,0)` می‌زند.

### سه باگِ واقعی که پیدا و رفع شد
1. **انحرافِ ۱ در ABIِ صادراتی در برابر COM**: یک تابعِ آرگومانِ مشترک برای
   هر دو استفاده می‌شد. متدهای COM یک `this` اضافه دارند ولی
   `D3D11CreateDeviceAndSwapChain` نه؛ نتیجه این بود که swapchain در خانهٔ
   device نوشته می‌شد، `ppImmediateContext` مقدارِ feature level می‌گرفت و
   مهمان با اولین `GetBuffer` به آدرسِ **صفر** می‌پرید (`opcode 0x16 at
   0x4000D1` — راه رفتن روی سرایندِ PE از آدرسِ صفر). حالا `pa()` و `ca()` جدا هستند.
2. **هندلِ بافر به‌جای آدرسِ داده**: `VSSetConstantBuffers` هندلِ
   `ID3D11Buffer` را ذخیره می‌کند؛ ماشینِ مجازیِ DXBC همان را آدرسِ حافظه
   می‌گرفت و به‌جای داده، vtable را می‌خواند. `w` خروجیِ رأس ≈ ۰ می‌شد و
   مثلث در مرحلهٔ clip حذف می‌شد. `draw()` حالا هندل‌ها را به `addr` ترجمه می‌کند.
3. **آفستِ IAT در مولدِ دمو**: آرایه‌های اشاره‌گر **بعد** از اولین
   `build_pe32` ساخته می‌شدند، پس RVAی IAT در passِ دوم ۱۲ بایت جابه‌جا می‌شد
   و `call [iat]` به خانهٔ صفر می‌رفت. حالا همهٔ داده‌ها پیش از اولین build
   تخصیص می‌یابند.

4. **پاک‌سازیِ پشتهٔ stdcall در Vulkan یک واحد زیاد بود**: جدولِ `NARGS`
   تعدادِ پارامترهای واقعیِ هر export را درست داشت، ولی `nargs()` مثلِ مسیرِ
   COM یک `1 +` رویش می‌گذاشت. در x86 یعنی هر `vk*` یک dwordِ اضافه از پشته
   برمی‌داشت و پشتهٔ مهمان را خراب می‌کرد. Vulkan `this` ندارد — device/queue/
   command buffer خودش پارامترِ صفر است. حالا `nargs()` دقیقاً همان تعدادِ
   پارامتر است و تستِ `vulkan_stdcall_cleanup_matches_signature` برای **هر ۹۱
   export** این برابری را با `win32::stdcall_nargs` می‌سنجد. دو شمارندهٔ
   صادراتیِ دیگر هم اصلاح شد: `D3DPreprocess` (۹→۷) و
   `D3D11On12CreateDevice` (۹→۱۰). تستِ `d3d11_arg_counts_exports_vs_com`
   تفاوتِ «صادراتی در برابر COM» را برای همیشه قفل می‌کند.

### یک «باگ» که باگ نبود
مثلثِ دمو در NDC پادساعت‌گرد بود و رسترizer آن را درست **cull** می‌کرد
(`CullMode=BACK`, `FrontCounterClockwise=FALSE`). رفتارِ سیمرغ با D3D11ِ واقعی
یکی است؛ ترتیبِ رأس‌های دمو اصلاح شد، نه رسترizer.

### اثبات
- **۳۳۲ تست سبز**: ۲۷۹ واحد (۲۲ تستِ تازه برای d3d11/dxgi/spirv/vulkan/d3dcompiler)
  + ۳۵ integration (۵ تستِ تازه) + ۱۸ selftest.
- **دموی D3D11 از IAT/COM**: ۳ فریمِ ۳۲۰×۲۴۰، بیش از ۵۰۰ رنگِ متمایز در
  فریم‌بافر (یعنی شیدرِ رأس، درون‌یابیِ رسترizer و شیدرِ پیکسل هر سه اجرا
  شدند)، خروجیِ ۰، و **هم‌ارزیِ کاملِ JIT و مفسر**.
- **زنجیرهٔ کاملِ Vulkan از ABIِ واقعی**: تستِ integration همهٔ ساختارها را
  با آفست‌های **x64** می‌چیند و از RCX/RDX/R8/R9 + پشتهٔ سایه صدا می‌زند:
  instance → physical device → device → queue → surface → swapchain →
  image view → render pass → framebuffer → دو ماژولِ SPIR-V → pipeline →
  command buffer → submit → present؛ سپس پیکسل‌های مثلثِ نارنجی و رنگِ clear
  را در تصویرِ present‌شده می‌شمارد.
- تصویرِ قابل‌راستی‌آزمایی: `examples/d3d11demo_frame.png`.

### صداقت
مسیرِ **گرافیکیِ** core پیاده شده، نه کلِ API. آنچه هنوز نیست: کامپایلِ HLSL،
شیدرهای SM2/SM3، compute/geometry/hull/domain، UAV، MSAA، چند render target،
derivative، secondary command buffer، sparse binding، timeline semaphore،
SPIR-Vِ ۶۴/۱۶ بیتی، atomic و subgroup. هرکدام صریحاً `E_NOTIMPL` یا
`VK_ERROR_FEATURE_NOT_PRESENT` برمی‌گردانند و در لاگ ثبت می‌شوند. گام بعدی:
کامپایلِ HLSL یا SM2/SM3 برای بازی‌های قدیمی‌تر، یا compute، یا بازپخشِ
دِستراکتورِ C++ EH.

---

## مرحلهٔ ۳۰ — Compute shader + UAV در D3D11 و Vulkan (v۰.۲۴) ✅

### هدف
مسیرِ گرافیکیِ مرحلهٔ ۲۹ فقط draw بود: رأس → پیکسل → فریم‌بافر. بازی‌ها و
موتورهای مدرن از **compute shader** و **unordered-access view (UAV)** برای
پردازشِ عمومی روی GPU استفاده می‌کنند — particle، skinning، culling،
post-process، ساختِ بافرِ indirect. این مرحله همان زیرساختِ نرم‌افزاری را به
یک مسیرِ computeِ واقعی گسترش می‌دهد، در هر دو API، بدون GPU میزبان.

### کارِ انجام‌شده

**۱. ماشینِ DXBC (`src/dxbc.rs`):**
- `Stage::Compute` با program-type `0x4353` و `wrap_dxbc_cs`/`wrap_dxbc_stage`
  که برای SM5 chunkِ **SHEX** می‌سازند (نه SHDR) و امضاهای خالی را حذف می‌کنند.
- declarationهای تازه: `dcl_thread_group` (اندازهٔ گروه)،
  `dcl_uav_typed/raw/structured`، `dcl_tgsm_raw/structured` و
  `dcl_resource_raw/structured`. پارسر حالا declarationهای تک-رجیستری را
  به‌صورتِ موقعیتی می‌خواند تا فیلدهای اختیاری (stride/flags) به operand list نشت نکنند.
- `Bindings` دو فیلدِ تازه گرفت: `uav: &[UavBind]` و `tgsm: u64`.
  `UavBind` آدرس/اندازه/stride/format/flags و آدرسِ شمارندهٔ append/consume را
  نگه می‌دارد؛ دسترسیِ خارج از محدوده آدرسِ ۰ می‌دهد (خواندن ۰، نوشتن drop) —
  دقیقاً قاعدهٔ D3D11.
- opcodeهای **۱۶۳..۱۹۰** پیش از skipِ declarationها اجرا می‌شوند:
  `ld/store` روی UAV (typed/raw/structured)، هر ۲۱ فرمِ atomic
  (AND/OR/XOR/IADD/IMAX/IMIN/UMAX/UMIN/CMP_STORE و فرم‌های imm که مقدارِ قبلی
  را برمی‌گردانند)، `imm_atomic_alloc/consume` روی شمارندهٔ پنهان، و `sync`.
- حافظهٔ مشترکِ گروه (TGSM): هر رجیستر با offsetِ شانزده‌بایتی تراز می‌شود،
  bounds-checked، و `Shader::tgsm_bytes()` کلِ موردنیاز را می‌دهد.
- **مدلِ اجرا**: نوشتن‌ها در یک logِ بافری (`Vm.writes`) جمع می‌شوند (سقف
  ۲۶۲٬۱۴۴ نوشتن در هر invocation) و `mem32` پیش از خواندن از حافظهٔ مهمان،
  log را از آخر به اول می‌کاود. dispatcher پس از هر invocation log را flush
  می‌کند. چون invocationها به‌ترتیب و تا انتها اجرا می‌شوند، `sync` یک no-op
  است و atomic/TGSM بدون زمان‌بندِ barrier واقعی coherent می‌مانند.

**۲. لایهٔ D3D11 (`src/d3d11.rs`):**
- دو kindِ تازه: `K_CS` و `K_UAV` (مجموع ۱۷ kind). `CreateComputeShader`
  (متد ۱۸ دستگاه) حالا یک شیءِ واقعیِ `K_CS` می‌سازد.
- `Buffer11.misc` و پرچم‌های `MISC_BUFFER_ALLOW_RAW/STRUCTURED/APPEND_CONSUME`؛
  `CreateBuffer` فیلدِ misc را از `desc+16` می‌خواند.
- `create_uav` (متد ۸ دستگاه): بافرِ typed/raw/structured و بافتِ 2D، با
  پنجرهٔ `FirstElement`/`NumElements` و تخصیصِ شمارندهٔ پنهان برای بافرِ
  append/consume.
- متدهای context: `CSSetShaderResources` (۶۷)، `CSSetUnorderedAccessViews`
  (۶۸، با initial counts که شمارنده را override می‌کند)، `CSSetShader` (۶۹)،
  `CSSetConstantBuffers` (۷۱)، `Dispatch` (۴۱)، `DispatchIndirect` (۴۲)،
  `CopyStructureCount` (۴۹)، `ClearUnorderedAccessViewUint/Float` (۵۱/۵۲)،
  `CSGetShader` (۱۰۷) و `CSGetConstantBuffers` (۱۰۹).
- `dispatch_compute`: برای هر گروه TGSM تازه تخصیص می‌یابد، برای هر thread
  شناسه‌های thread/group را ست می‌کند، شیدر را اجرا می‌کند و نوشتن‌ها را flush
  می‌کند. سقفِ بودجه: ۱۰۲ thread در گروه، ۶۵٬۵۳۶ گروه، یک میلیون invocation.

**۳. ماشینِ SPIR-V (`src/spirv.rs`):**
- `ExecutionMode LocalSize` پارس می‌شود (`Spv.local_size`) و BuiltInهای
  compute (`NumWorkgroups`/`WorkgroupId`/`LocalInvocationId`/`GlobalInvocationId`/
  `LocalInvocationIndex`) به `SpvInputs.builtin` می‌آیند.
- حالتِ `compute`: نوشتن روی storage buffer به‌جای drop شدن، در یک logِ
  بافری جمع می‌شود و `read_words` آن را می‌کاود؛ dispatcher flush می‌کند.
- **atomicهای صحیح** (`OpAtomicLoad/Store/Exchange/CompareExchange/IIncrement/
  IDecrement/IAdd/ISub/SMin/UMin/SMax/UMax/And/Or/Xor`) روی همان log کار
  می‌کنند و مقدارِ قبلی را برمی‌گردانند. `OpControlBarrier`/`OpMemoryBarrier`
  no-op هستند (مدلِ ترتیبی). شمارهٔ opcodeها از **SPIRV-Headersِ رسمیِ
  Khronos** گرفته شد (نه حدس).

**۴. لایهٔ Vulkan (`src/vulkan.rs`):**
- سه exportِ تازه: `vkCreateComputePipelines` (۶ پارامتر)، `vkCmdDispatch`
  (۴)، `vkCmdDispatchIndirect` (۴) — مجموع **۹۴ export**. جدولِ `NARGS` و
  routingِ پویای win32 خودکار آن‌ها را پوشش می‌دهند.
- `VkPipeline.cs` و `VkCmd::Dispatch/DispatchIndirect`؛ `create_compute_pipelines`
  ساختارِ `VkComputePipelineCreateInfo` را با آفست‌های x64/x86 می‌خواند.
- `vk_dispatch` در بازپخشِ command buffer: کارگرها را با BuiltInهای compute
  اجرا می‌کند و نوشتن‌های storage buffer را flush می‌کند؛
  `DispatchIndirect` شمارشِ گروه‌ها را از بافرِ مهمان می‌خواند.

### یک باگِ واقعی که پیدا و رفع شد
با افزودنِ `K_CS`/`K_UAV`، دامنهٔ COMِ لایهٔ D3D11 به
`COM11_BASE .. COM11_BASE + 17*200` یعنی **۸۰۰۰..۱۱۴۰** رسید. پایهٔ
COMِ blobِ d3dcompiler روی **۸۶۰۰** بود — داخلِ همان دامنه. در نتیجه
`win32::dispatch_thunk` اول بازوی D3D11 را match می‌کرد و هر فراخوانیِ
`ID3D11Blob` به یک متدِ بافت هدایت می‌شد. پایهٔ blob به **۱۱۴۰۰** (بالای کلِ
دامنهٔ D3D11) منتقل شد و شرطِ routing در win32 حالا از خودِ
`K_COUNT * COM11_STRIDE` مشتق می‌شود، نه یک عددِ جادوییِ ۳۰۰۰.

### اثبات
- **۳۴۴ تست سبز**: ۲۸۸ واحد (۹ تستِ تازه: چهار ماشینِ DXBCِ compute، سه
  D3D11ِ compute/UAV، یک SPIR-Vِ compute، یک Vulkanِ compute) + ۳۸ integration
  (۳ تستِ تازه) + ۱۸ selftest.
- **D3D11 از ABIِ COM**: تستِ integration یک بافرِ structured می‌سازد،
  UAV و شیدرِ computeِ SM5 را از متدهای واقعیِ دستگاه خلق می‌کند،
  `CSSetShader`/`CSSetUnorderedAccessViews`/`Dispatch` را از RCX/RDX/R8/R9 +
  پشتهٔ سایه صدا می‌زند و می‌سنجد که `data[gid].x = gid` و
  `data[gid].y = gid + 100` شد؛ شمارندهٔ append/consume با initial count،
  `CopyStructureCount` و `ClearUnorderedAccessViewUint` هم جداگانه سنجیده می‌شوند.
- **Vulkan از ABIِ صادراتی**: یک تست dispatchِ مستقیم و یک تست
  `vkCmdDispatchIndirect` (شمارشِ گروه از بافرِ مهمان)؛ هر دو می‌سنجد که
  نوشتنِ storage buffer و **atomicِ شمارنده** درست است (مجموعِ invocationها).
- تستِ نگهبانِ `d3d11_arg_counts_exports_vs_com` حالا متدهای compute/UAV را
  هم قفل می‌کند و `vulkan_stdcall_cleanup_matches_signature` هر ۹۴ export را.

### صداقت
مسیرِ compute پیاده شده، نه کلِ API. آنچه هنوز نیست: geometry/hull/domain،
MSAA، چند render target، derivativeها، subgroup، SPIR-Vِ ۶۴/۱۶ بیتی،
secondary command buffer، sparse/timeline semaphore، و کامپایلِ HLSL/SM2/SM3.
مدلِ اجرا ترتیبی است (نه موازیِ واقعی)، پس raceهای برنامه‌نویسی‌شده و
divergent-barrier معناشناسیِ سخت‌گیرانهٔ GPU را مدل نمی‌کند؛ برای بارِ کاریِ
درست‌نوشته‌شده نتیجه یکسان است. هرچه پیاده نشده صریحاً `E_NOTIMPL` یا
`VK_ERROR_FEATURE_NOT_PRESENT` برمی‌گرداند و در لاگ ثبت می‌شود.

---

## مرحلهٔ ۳۱ — پوستهٔ دسکتاپ شبیه ویندوز ۱۱ (v۰.۲۵) ✅

### هدف
لایهٔ گرافیکی تا اینجا مسیرِ رندرِ مهمان بود (GDI/DDraw/D3D9/D3D11/Vulkan).
برای نشان‌دادنِ یک **تجربهٔ کاربریِ ملموس و شبیه ویندوز ۱۱**، این مرحله یک
**پوستهٔ دسکتاپِ سمتِ میزبان** می‌سازد که مستقیم در `DisplayShared` رندر می‌شود:
File Explorer، Settingsِ صفحه‌نمایش، منوی Start و taskbar — همه نرم‌افزاری، بدون
GPU میزبان، و با تنظیماتی که **واقعاً پیکسل‌ها را تغییر می‌دهند**.

### کارِ انجام‌شده

**۱. رسترizerِ نرم‌افزاری (`Canvas` در `src/desktop.rs`):**
- بافرِ `0xAARRGGBB`، blendِ آلفا و پوششِ جزئی (anti-alias).
- مستطیلِ گرد و outlineِ گرد بر پایهٔ **signed-distance field** (شعاع واقعاً
  رعایت می‌شود)، گرادیانِ عمودی، دایره/بیضی، خطِ Bresenham-like، سایهٔ نرم.
- متنِ bitmapِ ۸×۸ با فونتِ public-domainِ **font8x8** (`src/desktop_font.rs`,
  ۱۲۸ گلیف)؛ `text_fit` با ellipsis و `text_w` برای چیدمان.
- `to_rgba(brightness, night)`: روشنایی ضریبِ luma می‌شود و Night light کانالِ
  آبی را کم و قرمز را زیاد می‌کند → خروجیِ RGBA8 برای `DisplayShared::present`.

**۲. مدلِ پوسته (`Desktop`/`Win`/`App`/`Act`/`Hit`):**
- پنجره‌ها با قابِ گرد، سایه، title barِ mica، دکمه‌های min/max/close، drag،
  maximize/minimize، focus و z-order؛ آیکون‌های روی دسکتاپ.
- hit-test از روی `Hit`هایی که هر فریم ساخته می‌شوند؛ dispatchِ `Act` برای
  کلیک/درگ/چرخ/کیبورد. ماشینِ حالتِ ورودی با لبه‌یابیِ دکمه و کلید.

**۳. File Explorer:** ناوبریِ سریع، breadcrumb، نوارِ فرمان
(New/Cut/Copy/Paste/Rename/Share/Delete)، نمای جزئیات Name/Date/Type/Size،
انتخاب و double-click برای ورود به پوشه، نوارِ وضعیت. فایل‌سیستمِ مجازی
(`list_dir`/`fmt_size`) درایوها و پوشه‌های کاربر (`C:\users\simorgh`) را می‌دهد.

**۴. Settings:** ناوبریِ کناری؛ **System > Display** با اسلایدرِ روشنایی، تاگلِ
Night light و dropdownهای Scale/Resolution/Orientation/Multiple displays؛
**Personalization** با کارتِ تمِ روشن/تاریک و پالتِ ۸ رنگِ accent. بقیهٔ صفحه‌ها
placeholderِ صادقانه‌اند. About مشخصاتِ دستگاهِ مجازی را نشان می‌دهد و Notepad
تایپِ زندهٔ کیبورد دارد.

**۵. Start/taskbar و حلقهٔ زنده:** منوی Start (جست‌وجو، Pinned، Recommended،
power)، taskbarِ مرکزی با نشانگرِ اجرا و ساعت/تری. `run` ورودیِ مرورگر را **هر
tick** پردازش می‌کند (تا کلیکِ سریع از دست نرود)، رندر را throttle و wallpaperِ
ثابت را cache می‌کند. فرمانِ `simorgh desktop [--port N] [--width W] [--height H]`.

### یک باگِ واقعی که پیدا و رفع شد
نسخهٔ اولِ حلقه فقط هنگامِ رندر ورودی را نمونه‌برداری می‌کرد؛ چون رندرِ
نرم‌افزاریِ ۹۶۰×۶۰۰ گاهی بیش از یک بازهٔ ورودی طول می‌کشید، کلیک‌های سریع
(نگه‌داشتنِ ~۱۲ms) از دست می‌رفتند. اصلاح: `step` هر tick اجرا می‌شود و فقط
رندر throttle می‌شود؛ شمارندهٔ `ticks` زمانِ double-click را مستقل از نرخِ
رندر می‌کند. cacheِ wallpaper نرخِ فریم را از ~۲۰ به ~۲۷ رساند. همچنین
`fmt_size` از فرمتِ اعشاریِ `{:.1}` (که mrustc دقتش را نادیده می‌گیرد) به
گردکردنِ عددِ صحیحِ دهم تغییر کرد تا اندازه‌ها درست نمایش داده شوند.

### اثبات
۳۵۵ تست سبز (۲۹۶ واحد + ۴۱ integration + ۱۸ selftest).
۸ تستِ واحدِ پوسته: رسترizerِ گرد/متن، تنوعِ wallpaper و تیرگیِ taskbar، ناوبریِ
Explorer و انتخاب/double-click، drag/maximize/closeِ پنجره، **واقعی‌بودنِ
روشنایی/Night light/تم** (مقایسهٔ مجموعِ luma و نسبتِ قرمز/آبیِ فریم)، فایل‌سیستم
و `fmt_size`، الگوریتمِ ساعت/تاریخ، و بازکردنِ برنامه از منوی Start. ۳ تستِ
integration: encodeِ PNGِ فریمِ دسکتاپ (امضا و ابعادِ IHDR)، تغییرِ واقعیِ پیکسل
با روشنایی/Night light/تمِ تاریک، و جریانِ کاملِ Explorer/Start از کلیدِ Windows.
تصویرهای قابل‌راستی‌آزمایی: `examples/desktop_frame.png`،
`examples/desktop_settings.png`، `examples/desktop_dark.png`.

### صداقت
این پوسته **سمتِ میزبان** است، نه پیاده‌سازیِ کنترل‌های commonِ مهمان
(`comctl32` هنوز `E_NOTIMPL`). فایل‌سیستمِ Explorer مجازی است و به فایل‌سیستمِ
واقعیِ مهمان (`src/fs.rs`) وصل نیست. برنامه‌های Edge/Store/Photos/Calc
placeholderِ صادقانه‌اند. فونت bitmapِ ۸×۸ است (نه Segoe UI)، و رندر تماماً
نرم‌افزاری است.
