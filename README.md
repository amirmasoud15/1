<div dir="rtl">

# سیمرغ (Simorgh)

**یک لایهٔ اجرای یکپارچهٔ ویندوز برای لینوکس — تماماً به زبان Rust، بدون Wine.**

سیمرغ یک لایهٔ سازگاریِ «از صفر» است: به‌جای تکیه بر Wine یا Proton یا هر
مترجم خارجی، خودش یک مفسر x86-64/x86، یک بارگذار PE، یک لایهٔ Win32 API و یک پل
syscall دارد که همگی در یک کریتِ Rust با **صفر وابستگی خارجی** (فقط کتابخانهٔ
استاندارد) نوشته شده‌اند. هدف، یک «چیزِ واحد» است، نه انبوهی از درایورها و
اجزای پراکنده.

</div>

---

<div dir="rtl">

## ⚠️ صادقانه دربارهٔ وضعیت فعلی

سیمرغ در نسخهٔ `0.3` یک **هستهٔ مفسرِ واقعی، سریع و تست‌شده** است، نه یک
جایگزین کامل Wine. آنچه امروز کار می‌کند:

- ✅ تفسیر گستردهٔ x86-64: ALU و پرچم‌ها، شیفت‌ها و **چرخش‌ها** (ROL/ROR/RCL/RCR)،
  IMUL/MUL/DIV/IDIV، Jcc/SETcc/CMOVcc، CALL/RET/PUSH/POP، LEA، MOVZX/MOVSX/MOVSXD،
  آدرس‌دهی RIP-relative و SIB
- ✅ **عملیات رشته‌ای با REP/REPE/REPNE** (MOVS/STOS/LODS/CMPS/SCAS)، عملیات بیتی
  (BT/BTS/BTR/BTC، BSF/BSR، TZCNT/LZCNT/POPCNT)، SHLD/SHRD، XADD/CMPXCHG/BSWAP،
  LOOP/ENTER/LEAVE، CPUID/RDTSC و ثبات‌های بایتِ بالا (AH/CH/DH/BH)
- ✅ **زیرمجموعهٔ SSE2**: جابه‌جایی XMM، حساب اسکالر تک‌دقتی/دودقتی
  (ADD/SUB/MUL/DIV/SQRT/MIN/MAX)، تبدیل‌ها (CVTSI2SD/CVTSD2SI/CVTSS2SD)،
  مقایسه (UCOMISD/COMISS) و منطق بسته‌ای (PXOR/PAND/POR/PCMPEQ)
- ✅ **اجرای برنامه‌های ۳۲ بیتی (x86)** با قرارداد فراخوانی **stdcall** — علاوه بر x64
- ✅ بارگذاری PE32/PE32+، تشخیص x86/x64/ARM64/ARM64EC، جدول import و ساخت IAT
- ✅ لایهٔ Win32 به‌صورت thunk (`WriteFile`, `ExitProcess`, `GetStdHandle`,
  `VirtualAlloc`, `HeapAlloc` و…) + پل syscall به سبک NT
- ✅ **بهینه‌سازیِ ~۹ برابری** هستهٔ مفسر نسبت به نسخهٔ پایه (بخش «کارایی» را ببینید)
- ✅ **۵۳ تست خودکار که همگی پاس می‌شوند** (۱۱ تست end-to-end + ۳۵ واحد + ۷ integration)

آنچه هنوز کار **نمی‌کند** (نقشهٔ راه):

- ❌ رابط گرافیکی (Win32 GUI/DirectX/Vulkan)، صدا، شبکه
- ❌ سطح کامل syscallهای NT و کتابخانه‌هایی مثل kernel32/user32/gdi32 به‌طور کامل
- ❌ اجرای ARM64 (فعلاً فقط تشخیص داده می‌شود) و دستورات پیشرفتهٔ AVX/AVX-512
- ❌ JIT/dynarec برای سرعتِ نزدیک به بومی (فعلاً مفسرِ correctness-firstِ بهینه)

**ادعای «اجرای عالیِ هر نرم‌افزار ویندوز» واقع‌بینانه نیست** — Wine حاصل
۳۰ سال و میلیون‌ها خط کد است. سیمرغ یک پایهٔ یکپارچه و واقعی است که می‌تواند
برنامه‌های سادهٔ x64 و x86 را اجرا کند و مسیر رشدش مشخص است. این صداقت، بخشی از
طراحی است.

</div>

---

<div dir="rtl">

## معماری — یک خط لولهٔ واحد

همهٔ اجزا یک مدل حافظهٔ مهمان (`GuestMemory`) را به اشتراک می‌گذارند:

</div>

```text
  .exe (PE) ──> pe::PeFile ──> load_into(GuestMemory)
                    │                 │
                    └─ imports > win32::resolve_imports (IAT thunks)
                                      │
  cpu::Cpu::run ──> step() ──> CALL thunk ──> win32::dispatch_thunk
                             └> SYSCALL    ──> win32::syscall
```

<div dir="rtl">

| ماژول | نقش |
|---|---|
| `src/memory.rs` | حافظهٔ مهمان تُنُک (صفحه‌های ۴KiB) با کشِ صفحه و هشِ سریع — مسیر گرمِ بدون تخصیص |
| `src/cpu.rs` | مفسر x86-64/x86 + SSE2؛ روی **هر معماری میزبان** (از جمله ARM64) اجرا می‌شود |
| `src/pe.rs` | تحلیل و بارگذاری PE32/PE32+، تشخیص معماری، import و IAT |
| `src/win32.rs` | لایهٔ Win32 به‌صورت thunk (x64 و stdcall) + پل syscall؛ بدون DLL واقعی ویندوز |
| `src/selftest.rs` | برنامه‌های تست دست‌ساز + سازندهٔ PE مصنوعی (۶۴ و ۳۲ بیتی) |
| `src/lib.rs` | API یکپارچه (`run_pe_bytes`, `run_pe_file`, `Report`) |
| `src/main.rs` | CLI واحد: `run`, `info`, `selftest`, `doctor`, `version`, `help` |

ایدهٔ thunk همان الگوی معماریِ FEX و Hangover است (مرزِ فراخوانی به کتابخانهٔ
میزبان)، اما اینجا **به‌صورت بومی و یکپارچه** با مفسر ساخته شده — نه یک جزء
جداگانه. پروژه‌های Wine/FEX/Box64/Hangover فقط **الگو** هستند، نه وابستگی.

</div>

---

<div dir="rtl">

## کارایی — بهینه‌سازیِ هسته

سه لایه بهینه‌سازی روی حافظه و واکشی دستور اعمال شد (همگی بدون تخصیص در مسیر
گرم): صفحه‌ها در یک `Vec` با اندیس پایدار، هشِ سریعِ Fx-style به‌جای SipHash، و
یک **کشِ صفحهٔ مستقیم‌نگاشت با ۶۴ خانه** که دسترسیِ رایجِ «همان صفحه» را به یک
اندیس آرایه تبدیل می‌کند. واکشی دستور نیز مستقیماً از حافظهٔ مهمان انجام می‌شود.

نتیجه روی یک حلقهٔ محکِ ۵ میلیون تکراری (xor/mov/add/dec/jnz):

</div>

```text
پایه (۰.۲):        ۱.۹۳ MIPS   (۷.۷۷ ثانیه)
بهینه (۰.۳):      ~۱۷–۲۰ MIPS  (~۰.۸ ثانیه)   ← ~۹ برابر سریع‌تر
```

<div dir="rtl">

درستیِ خروجی در هر دو حالت یکسان است (مجموع ۱ تا ۵ میلیون به پیمانهٔ ۲³²).
این اعداد روی ماشینِ توسعه اندازه‌گیری شده‌اند و بسته به سخت‌افزار تغییر می‌کنند.

</div>

---

<div dir="rtl">

## نصب — روی هر توزیع لینوکس

سیمرغ فقط به ابزار Rust نیاز دارد و چون **هیچ کریت خارجی** ندارد، ساختش
کاملاً آفلاین است (چیزی از crates.io دانلود نمی‌شود).

</div>

```bash
# 1) نصب Rust (یک‌بار، روی هر توزیعی)
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source "$HOME/.cargo/env"
# یا بستهٔ توزیع: apt install cargo rustc / dnf install cargo rustc / pacman -S rust

# 2) ساخت و نصب سیمرغ
./install.sh
```

<div dir="rtl">

اسکریپت نصب، باینری را در `~/.local/bin/simorgh` می‌گذارد و بلافاصله
self-testها را اجرا می‌کند. برای حذف: `./uninstall.sh`.

اگر ترجیح می‌دهید دستی بسازید:

</div>

```bash
cargo build --release
./target/release/simorgh selftest
```

---

<div dir="rtl">

## استفاده

</div>

```bash
simorgh doctor                 # گزارش آمادگی میزبان
simorgh info program.exe       # بررسی PE (هر معماری: x86/x64/ARM64)
simorgh run program.exe --echo # اجرای برنامهٔ x64 یا x86 و نمایش خروجی
simorgh selftest               # اجرای تست‌های درستیِ داخلی
```

<div dir="rtl">

### نمونه‌های همراه

دو فایل PE واقعی و قابل اجرا در پوشهٔ `examples/` آمده است:

</div>

```bash
simorgh run examples/hello.exe     # برنامهٔ ۶۴ بیتی → Hello from Simorgh!
simorgh run examples/hello32.exe   # برنامهٔ ۳۲ بیتی (stdcall) → Hello from Simorgh x86!
```

<div dir="rtl">

نمونهٔ خروجی `selftest` (همه پاس):

</div>

```text
  [PASS] arith            sum 1..10 = 55
  [PASS] hello            WriteFile thunk + ExitProcess
  [PASS] factorial        5! = 120 (CALL/RET/IMUL/Jcc)
  [PASS] syscall_bridge   syscall write+exit
  [PASS] cpu_extended     shifts/SETcc/MOVZX/DIV/NEG/IMUL/PUSH/POP -> 63
  [PASS] sbb_adc          64-bit SBB/ADC chain -> 5
  [PASS] pe_end_to_end    parse->load->IAT->indirect CALL->ExitProcess(55)
  [PASS] hello_iat        WriteFile+ExitProcess through real PE import table
  [PASS] string_rep       REP MOVSB + WriteFile
  [PASS] sse_float        SSE2 (3+2)*2 = 10
  [PASS] pe32_stdcall     PE32 parse->load->IAT->stdcall ExitProcess(77)

11/11 tests passed
```

---

<div dir="rtl">

## تست

</div>

```bash
cargo test          # ۳۵ تست واحد + ۷ تست integration
simorgh selftest    # ۱۱ تست end-to-end داخل خود باینری
```

<div dir="rtl">

## نقشهٔ راه

۱. **گسترش سطح Win32** — فایل/حافظه/رجیستری/پردازش به‌صورت بومی در Rust.
۲. **JIT/dynarec** (x86→ARM64 و x86→x86) به سبک FEX/Box64 برای سرعتِ نزدیک به بومی.
۳. **اجرای ARM64** روی میزبان ARM64 و دستورات پیشرفتهٔ SIMD (AVX/AVX-512).
۴. **لایهٔ گرافیکی** — نگاشت DXGI/Direct3D به Vulkan میزبان.
۵. **سطح کامل NT syscall** و سازگاری با برنامه‌های پیچیده‌تر.

هر مرحله، همان مدل حافظه و همان لایهٔ thunk را حفظ می‌کند — این یعنی
«یک چیزِ واحد» که رشد می‌کند، نه انبوهی از اجزای ناهماهنگ.

## پروانه

MIT. پوشهٔ `legacy/` نسخهٔ اولیهٔ Python (بایگانی‌شده) است که با رویکرد
orchestrationِ Wine ساخته شده بود و دیگر مسیرِ پروژه نیست.

</div>
