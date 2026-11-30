<div dir="rtl">

# سیمرغ (Simorgh)

**یک لایهٔ اجرای یکپارچهٔ ویندوز برای لینوکس — تماماً به زبان Rust، بدون Wine.**

سیمرغ یک لایهٔ سازگاریِ «از صفر» است: به‌جای تکیه بر Wine یا Proton یا هر
مترجم خارجی، خودش یک مفسر x86-64، یک بارگذار PE، یک لایهٔ Win32 API و یک پل
syscall دارد که همگی در یک کریتِ Rust با **صفر وابستگی خارجی** (فقط کتابخانهٔ
استاندارد) نوشته شده‌اند. هدف، یک «چیزِ واحد» است، نه انبوهی از درایورها و
اجزای پراکنده.

</div>

---

<div dir="rtl">

## ⚠️ صادقانه دربارهٔ وضعیت فعلی

سیمرغ در نسخهٔ `0.2` یک **هستهٔ مفسرِ واقعی و تست‌شده** است، نه یک جایگزین
کامل Wine. آنچه امروز کار می‌کند:

- ✅ تفسیر دستورات x86-64 (ALU، پرچم‌ها، شیفت‌ها، IMUL/DIV، Jcc/SETcc/CMOVcc،
  CALL/RET/PUSH/POP، LEA، MOVZX/MOVSX، آدرس‌دهی RIP-relative و SIB)
- ✅ بارگذاری فایل‌های PE ویندوز (PE32/PE32+)، تشخیص x86/x64/ARM64/ARM64EC،
  جدول import و ساخت IAT
- ✅ اجرای برنامه‌های x64 که از زیرمجموعهٔ پیاده‌سازی‌شدهٔ Win32 استفاده می‌کنند
  (`WriteFile`, `ExitProcess`, `GetStdHandle`, `VirtualAlloc`, `HeapAlloc` و…)
- ✅ پل syscall به سبک NT (`write` / `exit` / `alloc`)
- ✅ **۲۷ تست خودکار که همگی پاس می‌شوند** (۸ تست end-to-end + ۱۳ واحد + ۶ integration)

آنچه هنوز کار **نمی‌کند** (نقشهٔ راه):

- ❌ رابط گرافیکی (Win32 GUI/DirectX/Vulkan)، صدا، شبکه
- ❌ سطح کامل syscallهای NT و کتابخانه‌هایی مثل kernel32/user32/gdi32 به‌طور کامل
- ❌ برنامه‌های x86 (۳۲ بیتی) و ARM64 به‌صورت اجرایی (فعلاً فقط تشخیص داده می‌شوند)
- ❌ JIT/dynarec برای سرعت بالا (فعلاً مفسرِ correctness-first)

**ادعای «اجرای عالیِ هر نرم‌افزار ویندوز» واقع‌بینانه نیست** — Wine حاصل
۳۰ سال و میلیون‌ها خط کد است. سیمرغ یک پایهٔ یکپارچه و واقعی است که می‌تواند
برنامه‌های سادهٔ x64 را اجرا کند و مسیر رشدش مشخص است. این صداقت، بخشی از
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
                    └─ imports ─> win32::resolve_imports (IAT thunks)
                                      │
  cpu::Cpu::run ──> step() ──> CALL thunk ──> win32::dispatch_thunk
                             └> SYSCALL    ──> win32::syscall
```

<div dir="rtl">

| ماژول | نقش |
|---|---|
| `src/memory.rs` | حافظهٔ مهمانِ تُنُک (صفحه‌های ۴KiB)، پشتیبانی از image base بالا |
| `src/cpu.rs` | مفسر x86-64؛ روی **هر معماری میزبان** (از جمله ARM64) اجرا می‌شود |
| `src/pe.rs` | تحلیل و بارگذاری PE، تشخیص معماری، import و IAT |
| `src/win32.rs` | لایهٔ Win32 به‌صورت thunk + پل syscall؛ بدون DLL واقعی ویندوز |
| `src/selftest.rs` | برنامه‌های تست دست‌ساز + سازندهٔ PE مصنوعی |
| `src/lib.rs` | API یکپارچه (`run_pe_bytes`, `run_pe_file`, `Report`) |
| `src/main.rs` | CLI واحد: `run`, `info`, `selftest`, `doctor`, `version`, `help` |

ایدهٔ thunk همان الگوی معماریِ FEX و Hangover است (مرزِ فراخوانی به کتابخانهٔ
میزبان)، اما اینجا **به‌صورت بومی و یکپارچه** با مفسر ساخته شده — نه یک جزء
جداگانه. پروژه‌های Wine/FEX/Box64/Hangover فقط **الگو** هستند، نه وابستگی.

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
simorgh run program.exe --echo # اجرای برنامهٔ x64 و نمایش خروجی
simorgh selftest               # اجرای تست‌های درستیِ داخلی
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

8/8 tests passed
```

---

<div dir="rtl">

## تست

</div>

```bash
cargo test          # ۱۳ تست واحد + ۶ تست integration
simorgh selftest    # ۸ تست end-to-end داخل خود باینری
```

<div dir="rtl">

## نقشهٔ راه

۱. **گسترش سطح Win32** — فایل/حافظه/رجیستری/پردازش به‌صورت بومی در Rust.
۲. **مفسر x86 (۳۲ بیتی)** و سپس اجرای ARM64 روی میزبان ARM64.
۳. **JIT/dynarec** (x86→ARM64 و x86→x86) به سبک FEX/Box64 برای سرعت.
۴. **لایهٔ گرافیکی** — نگاشت DXGI/Direct3D به Vulkan میزبان.
۵. **سطح کامل NT syscall** و سازگاری با برنامه‌های پیچیده‌تر.

هر مرحله، همان مدل حافظه و همان لایهٔ thunk را حفظ می‌کند — این یعنی
«یک چیزِ واحد» که رشد می‌کند، نه انبوهی از اجزای ناهماهنگ.

## پروانه

MIT. پوشهٔ `legacy/` نسخهٔ اولیهٔ Python (بایگانی‌شده) است که با رویکرد
orchestrationِ Wine ساخته شده بود و دیگر مسیرِ پروژه نیست.

</div>
