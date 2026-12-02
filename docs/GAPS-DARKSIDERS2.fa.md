# تحلیل شکاف: اجرای Darksiders 2 روی سیمرغ

> این سند یک **فهرست actionable از نواقص** است: چه چیزهایی باید به سیمرغ اضافه
> شود تا بتواند یک بازی تجاریِ واقعی مثل **Darksiders II** (نسخهٔ ۲۰۱۲، PC) را
> اجرا کند. هر شکاف با **شدت**، **وابستگی** و **تخمین تلاش** علامت‌گذاری شده تا
> بشود آن را به issue/مرحله تبدیل کرد. مبنای تحلیل، کدِ مخزن در v0.4 بود؛
> **به‌روزرسانی v0.6:** آیتم‌های انجام‌شده با ✅ و شمارهٔ تست علامت خورده‌اند.
>
> راهنمای شدت: 🔴 بحرانی (بدون آن بازی اصلاً بالا نمی‌آید) · 🟠 مهم (بدون آن
> بازی ناقص/خراب اجرا می‌شود) · 🟡 متوسط (کیفیت/سازگاری) · ⚪ اختیاری.

---

## ۱. هدف: مشخصات فنی Darksiders II

| مؤلفه | مقدار | منبع |
|---|---|---|
| موتور | Phoenix Engine (اختصاصی Vigil Games) | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| گرافیک | **Direct3D 9.0c**، Shader Model 3.0 | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| اجرایی | **۳۲-بیتی (x86)** — نیازمند پرچم LAA روی ماشین‌های جدید | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| فیزیک | **Havok Physics** | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| صدا | **Wwise** (Audiokinetic) | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| رابط کاربری | **Scaleform GFx** (مبتنی بر Flash) | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| میان‌پرده | **Bink Video** | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| DRM | **Steam / Steamworks** (حساب آنلاین Steam) | [8](https://run4tech.net/system-requirements/darksiders-2/) |
| حافظه/دیسک | ۲ GB RAM · ~۲۰ GB دیسک · GPU با ۵۱۲ MB VRAM | [1](https://www.pcgamingwiki.com/wiki/Darksiders_II) |
| نسخهٔ Deathinitive | همان DX9.0c و ۳۲-بیتی؛ DX11/DX12 فقط در شاخهٔ بتا؛ ویندوز ۶۴-بیتی الزامی | [2](https://www.pcgamingwiki.com/wiki/Darksiders_II:_Deathinitive_Edition) |

**نتیجهٔ کلیدی:** بازی یک PE **۳۲-بیتی** است که به **x87 FPU**، **SSE کامل**،
**چندریسمانی**، **Direct3D 9**، **Wwise**، **Scaleform**، **Bink** و **Steam**
تکیه دارد. هیچ‌کدام از این‌ها امروز در سیمرغ وجود ندارد؛ بنابراین شکاف از جنس
«چند API کم» نیست، بلکه «چند زیرسیستم کاملِ غایب» است.

---

## ۲. مبنای فعلی سیمرغ (v0.6)

آنچه **هست** (تا صادقانه شکاف را نسبت به آن بسنجیم):

- مفسر x86-64/x86 با زیرمجموعهٔ SSE2 (اسکالر + چند عملگر بسته‌ای) و
  **x87 کامل (D8–DF، جدید در v0.5)**؛ JIT بلوکی فقط برای **حالت ۶۴-بیتی**
  و فقط دستورهای **صحیح/منطقی** (بدون SSE/x87).
- بارگذار PE: تحلیل هدر/بخش/import و ساخت IAT؛ **اعمال Base Relocation
  (جدید در v0.5)** با `load_into_base`؛ هنوز **فقط خودِ exe** بار می‌شود.
- ۴۲ thunk ویندوزی: ۲۱ تای v0.4 + **۲۱ تای جدید v0.5**: `CreateFileA/W,
  ReadFile, SetFilePointer, GetFileSize, CloseHandle, FlushFileBuffers,
  GetSystemInfo, GetVersionExA, IsProcessorFeaturePresent,
  GetCurrentProcessId/ThreadId, IsDebuggerPresent, SetUnhandledExceptionFilter,
  OutputDebugStringA, GetSystemTimeAsFileTime, GetModuleFileNameA,
  GetCommandLineA, VirtualProtect, GetCurrentProcess/Thread`
  (+ `WriteFile` حالا روی دستهٔ فایل واقعی هم می‌نویسد).
- پل syscall: فقط `write / exit / alloc`.
- نمایشگر زندهٔ فریم‌بافر نرم‌افزاری (canvas مرورگر) — مخصوص دموی داخلی.
- **۱۰۵ تست خودکار پاس**: ۸۲ واحد + ۱۳ selftest + ۱۰ integration.
- **ریسمان/همگام‌سازی، SEH x86، TEB/PEB/FS/GS و پنجره/پیام (v0.6)** —
  مدل ریسمان مهمان cooperative، زنجیرهٔ exception، حلقهٔ پیام با WndProc مهمان.
  thunkها حالا **۱۲۸** تا هستند (۴۲ تای v0.5 + ۸۶ تای جدید).

آنچه **نیست** (در یک نگاه): سگمنت/TEB/PEB واقعی، SEH، ریسمان، بارگذاری DLL،
TLS، منابع PE، رجیستری/همگام‌سازی، Direct3D، صدا، ورودیِ کامل، ویدیو،
Scaleform، Steam، پنجره/پیام، JIT ۳۲-بیتی.

---

## ۳. فهرست نواقص (دسته‌بندی‌شده)

### الف) پردازنده و ISA — 🔴 بحرانی

بازی ۳۲-بیتی است و موتور Phoenix/Havok به‌شدت از ممیز شناور استفاده می‌کند.

- [x] 🔴 **x87 FPU کامل** (`D8–DF`) — ✅ **انجام شد در v0.5 (مفسر)**:
  پشتهٔ `ST(0)..ST(7)`، همهٔ گروه‌های D8–DF شامل `FLD/FST(P)/FILD/FIST(P)/
  FADD/FSUB(R)/FMUL/FDIV(R)/FSQRT/FCOM(P)/FUCOM(P)/FCOMI/FTST/FXAM/FCHS/FABS/
  FXCH/FLDZ/FLD1/FLDPI/F2XM1/FYL2X(P1)/FSCALE/FRNDINT/FPREM(1)/FXTRACT/FSIN/
  FCOS/FSINCOS/FPTAN/FPATAN/FBLD/FBSTP/FLDENV/FNSTENV/FNSAVE/FRSTOR/FNSTCW/
  FLDCW/FNSTSW/FNCLEX/FNINIT/FFREE/F(INC|DEC)STP` + چهار حالت گردکردن.
  **۱۴ تست پاس** (۴ حالت + ۱۰ سطح CPU؛ مثل `sqrt(3²+4²)=5` و `sin(π)<1e-12`).
  فایل: `src/x87.rs` + `fpu_exec` در `src/cpu.rs`. مسیر JIT هنوز x87 ندارد
  (آیتم جدا در بخش «م»).
- [x] 🔴 **SSE/SSE2/SSE3 کامل‌تر** — ✅ **v0.9** (مرحلهٔ ۳): عملگرهای بسته‌ای `MULPS/MULPD/ADDPS/…`،
  `SHUFPS/SHUFPD/UNPCK*`, `MOVAPS/MOVUPS/MOVDQA/MOVDQU`, `CVTPS2PI/CVTPI2PS`,
  `RSQRTSS/RCPSS`, `MAXPS/MINPS`, `CMPPS/CMPPD` با مقایسه‌های بسته‌ای،
  `PEXTRW/PINSRW`, `PSLL*/PSRL*/PSRA*`, `PACKSS*/PUNPCK*`. Havok و رندرِ نرم‌افزاری
  به این‌ها نیاز دارند. **انجام شد** (`src/sse.rs` + emission بومی JIT).
- [x] 🟠 **SSSE3/SSE4.1** — ✅ **v0.9**: `PSHUFB`, `PTEST`,
  `BLEND*`, `ROUNDPS`, `DPPS`. **انجام شد** (دروازهٔ CPUID میزبان).
- [x] 🔴 **JIT حالت ۳۲-بیتی** — ✅ **انجام شد در v0.8** (مرحلهٔ ۲ نقشهٔ
  ۱۰ مرحله‌ای): mode32 روی همان dynarec با zext/wrap ۴ GiB و push چهاربایتی.
  **۱۲۳۵ MIPS** (~۶۴× مفسر)، صفر fallback در حلقهٔ داغ، ۱۰ تست
  هم‌ارزی تفاضلی. (JIT برای SSE/x87 هنوز مانده — ردیف بعدی.)
- [x] 🟠 **JIT برای SSE** — ✅ **v0.9**: emission بومی XMM در JIT (`emit_sse`)،
  حلقهٔ داغ **~۱۱۰۰ MIPS با صفر fallback**؛ ۱۰ تست هم‌ارزی تفاضلی.
  (JIT برای x87 هنوز مانده — مسیر داغِ x87 فعلاً به مفسر برمی‌گردد.)
- [x] 🟠 **سگمنت‌ها و TEB/PEB واقعی** — ✅ **انجام شد در v0.6**: پیشوندهای
  FS/GS در مفسر اعمال می‌شوند؛ TEB کامل هر ریسمان (`FS:[0]` زنجیرهٔ SEH،
  `FS:[0x18]` self، `FS:[0x2C]` آرایهٔ TLS، `FS:[0x30]` PEB، ClientId،
  StackBase/Limit) و PEB (BeingDebugged، ImageBase، ProcessParameters با
  CommandLine یونیکد). در x64 معادل `GS:[0x30]`/`GS:[0x60]`. تست
  `fs_segment_reads_teb_and_peb` پاس. فایل: `src/sched.rs` (init_process).
- [x] 🔴 **SEH / exceptions (x86)** — ✅ **انجام شد در v0.6**: زنجیرهٔ
  `FS:[0]` (EXCEPTION_REGISTRATION_RECORD)، `RaiseException` با پیمایش زنجیره
  و فراخوانی handler مهمان از طریق `call_guest` (ContinueExecution/ContinueSearch)،
  CONTEXT کامل x86، فیلتر unhandled، و `RtlUnwind` با redirect. سگمنت‌های
  FS/GS واقعی: `FS:[0x18]`=TEB، `FS:[0x30]`=PEB، `FS:[0x2C]`=TLS،
  `GS:[0x30]`/`GS:[0x60]` در x64. **۴ تست + selftest ضمنی**. فایل: `src/seh.rs`.
  ✅ **SEH جدولی x64 نیز در v0.15 انجام شد** (`src/unwind.rs`): `.pdata`/`.xdata`،
  همهٔ UWOPها، `RtlLookupFunctionEntry`/`RtlVirtualUnwind`/`RtlAddFunctionTable`/
  `RtlUnwindEx`/`RtlRaiseException`، dispatch دوستوره‌ای با `__except`/`__finally`
  و شبیه‌سازی `__C_specific_handler` از `SCOPE_TABLE`؛ خطاهای CPU نیز route می‌شوند.
- [ ] 🟡 **دستورهای متفرقه**: `CPUID` با برگ‌های واقعی (ویژگی‌های SSE/x87 را
  گزارش کند)، `RDTSC` با زمان واقعی، `XGETBV`, `FXSAVE/FXRSTOR`, `LDMXCSR/
  STMXCSR`, `MFENCE/SFENCE/LFENCE`, `CMPXCHG16B`, `MOVBE`. تلاش: کم تا متوسط.

### ب) بارگذار PE — 🔴 بحرانی

- [x] 🔴 **اعمال Base Relocation** — ✅ **انجام شد در v0.5**:
  `pe.load_into_base(mem, base)` جدول `.reloc` را پیمایش و انواع
  `ABSOLUTE/HIGH/LOW/HIGHLOW/HIGHADJ/DIR64` را اعمال می‌کند (HIGHADJ ورودی
  کمکیِ low را مصرف می‌کند). **۳ تست پاس** (DIR64+HIGHLOW با delta=0x40000000،
  بار در base ترجیحی = بدون تغییر، و تستِ skipِ HIGHADJ). پیش‌نیاز بارگذاری
  DLL در base غیرترجیحی حالا مهیاست.
- [x] 🔴 **بارگذاری DLL و وابستگی‌ها** — ✅ **انجام شد در v0.7** (مرحلهٔ ۱
  نقشهٔ ۱۰ مرحله‌ای): `loader.rs` جدول ماژول‌ها، حل بازگشتی وابستگی از دیسک،
  relocation در base غیرترجیحی، `DllMain(ATTACH/DETACH)` و refcount دارد؛
  جدول export (نام/ordinal/forwarder) در `pe.rs` تحلیل می‌شود. DLLهای سیستمی
  به لایهٔ thunk نگاشت می‌شوند. تست integration: EXE ← IAT ← DLL واقعی.
- [x] 🔴 **`LoadLibrary`/`GetProcAddress`/`FreeLibrary`** — ✅ **انجام شد در
  v0.7**: thunkهای ۱۲۸–۱۳۸ شامل `LoadLibraryA/W/Ex`, `GetProcAddress`
  (نام/ordinal)، `FreeLibrary`, `GetModuleHandleA/W/Ex`, `GetModuleFileNameA/W`.
  selftest: بارگذاری پویا از دیسک + صدا زدن export → ۴۷.
- [x] 🟠 **TLS (Thread Local Storage)** — ✅ **انجام شد در v0.15**: دایرکتوری
  TLS (directory[9]) پارس می‌شود، `_tls_index` نوشته می‌شود، بلوکِ دادهٔ هر
  ریسمان از `gs:[0x58]`/`fs:[0x2C]` خوانده می‌شود و callbackهای
  ATTACH/DETACH اجرا می‌شوند (`sched.rs::init_tls_module`). `TlsAlloc/GetValue/
  SetValue/Free` از v0.6 موجود بود (آینهٔ `teb+0x800`).
- [x] 🟠 **منابع PE (`.rsrc`)** — ✅ **انجام شد در v0.15** (`src/rsrc.rs`):
  درختِ type→name→language، `FindResource(Ex)/LoadResource/LockResource/
  SizeofResource/FreeResource`، `LoadStringA/W`، `LoadIcon/LoadImage/LoadBitmap`
  (رمزگشایی DIB ۱/۴/۸/۲۴/۳۲-بیتی)، `LoadMenu/DestroyMenu` و
  `GetFileVersionInfo/VerQueryValue`. manifest هنوز به‌صورتِ خام قابل خواندن است.
- [x] 🟡 **Delay-load imports** (directory[13]) — ✅ **انجام شد در v0.15**:
  `ImgDelayDescr` پارس و IAT آن زودتر bind می‌شود (حتی بدون helperِ CRT).
  **Bound imports** (directory[1]) هنوز پیاده نیست (تلاش: کم).
- [ ] 🟠 **پرچم LAA و فضای آدرس بزرگ**: بازی ۳۲-بیتی با `/LARGEADDRESSAWARE`
  تا ~۳–۴ GB آدرس می‌خواهد. مدل حافظهٔ فعلی تُنُک است ولی باید `image_base`
  و تخصیص‌ها در فضای ۳۲-بیتیِ بالا (نه فقط `0x2000_0000`) مدیریت شوند و
  `HeapAlloc`های بزرگ پاسخ بگیرند. تلاش: متوسط.
- [ ] 🟡 **CRT/MSVC runtime**: بازی با MSVC ساخته شده؛ `msvcr100.dll`/
  `msvcp100.dll` (یا مشابه) باید یا thunk شوند یا بارگذاری. تلاش: متوسط.

### ج) مدیریت حافظه — 🟠 مهم

- [ ] 🔴 **`VirtualProtect`/`VirtualQuery`**: 🟨 **نیمی انجام شد (v0.5)** —
  `VirtualProtect` پذیرفته می‌شود و مجوز قبلی را برمی‌گرداند (۱ تست)؛ اما
  صفحه‌ها هنوز ضمنی R/W/X هستند و `VirtualQuery` پیاده نیست. اعمال واقعی
  مجوز + پرس‌وجو باقی است. تلاش: متوسط.
- [ ] 🟠 **Guard pages و تشخیص سرریز پشته**: `PAGE_GUARD`، `SetThreadStackGuarantee`.
  تلاش: کم.
- [ ] 🟠 **Memory-mapped files**: `CreateFileMapping/MapViewOfFile/UnmapViewOfFile`
  — برای بارگذاری سریع assetهای چندگیگابایتی. تلاش: متوسط.
- [ ] 🟡 **`VirtualAlloc` با `MEM_RESERVE`/`MEM_COMMIT` جداگانه، `MEM_RELEASE`،
  `MEM_RESET`** و آدرس‌دهی `lpAddress` ثابت. تلاش: کم.
- [ ] 🟡 **Heapهای متعدد و `HeapReAlloc/HeapSize/HeapValidate`**. تلاش: کم.

### د) سطح Win32 هسته — 🔴 بحرانی

بازی صدها API صدا می‌زند؛ در v0.6 حالا ۱۲۸ thunk هست. مهم‌ترین‌های غایب:

- [x] 🔴 **فایل I/O — هستهٔ خواندن/نوشتن** — ✅ **انجام شد در v0.5**:
  `CreateFileA/W` (پنج disposition، نگاشت مسیر ویندوز→میزبان با قرارداد
  درایو `Z:` مثل Wine)، `ReadFile, WriteFile(روی دستهٔ واقعی), SetFilePointer,
  GetFileSize, FlushFileBuffers, CloseHandle`. **۲ تست end-to-end پاس**
  (ساخت/خواندن/بستن و نوشتن/seek/خواندنِ مجدد روی فایل واقعی میزبان).
- [ ] 🔴 **فایل I/O — بقیه**: `SetFilePointerEx/GetFileSizeEx,
  GetFileAttributesEx, FindFirstFile/FindNextFile, CreateDirectory,
  GetFileInformationByHandle`. بازی ~۲۰ GB asset را از آرشیوها می‌خواند و
  فهرست‌کردن پوشه لازم می‌شود. تلاش: متوسط.
- [x] 🔴 **ریسمان و همگام‌سازی** — ✅ **انجام شد در v0.6**: مدل ریسمان مهمان
  (چند context با حافظهٔ مشترک + زمان‌بند cooperative با quantum و blocking
  واقعی): `CreateThread/ExitThread/Resume/Suspend/SwitchToThread, SleepEx,
  WaitForSingleObject(Ex)/WaitForMultipleObjects (تک/همه، timeout)،
  CreateEventA/W/SetEvent/ResetEvent/PulseEvent (auto/manual)،
  CreateMutexA/W/ReleaseMutex (مالکیت + بازگشتی + abandoned)،
  CreateSemaphoreA/W/ReleaseSemaphore، InitializeCriticalSection(AndSpinCount)/
  Enter/Leave/TryEnter/Delete (بازگشتی)، TlsAlloc/Free/Get/Set (آرایهٔ TLS در
  TEB)، InterlockedIncrement/Decrement/Exchange/CompareExchange/ExchangeAdd،
  GetExitCodeThread. **۹ تست سطح CPU + ۱ selftest + ۱ integration با IAT واقعی**.
  فایل: `src/sched.rs`. (موازی‌سازی میزبان واقعی هنوز نیست — semantics درست،
  اجرا cooperative.)
- [x] 🔴 **ماژول/پروسه — اطلاعات سیستم** — ✅ **انجام شد در v0.5**:
  `GetSystemInfo` (ساختار کامل x64 و x86)، `GetVersionExA` (Win10 19041)،
  `IsProcessorFeaturePresent` (SSE/SSE2/…)، `GetCurrentProcess/Thread`
  (دستهٔ شبه‌منفی)، `GetCurrentProcessId/ThreadId, GetModuleFileNameA,
  GetCommandLineA, GetSystemTimeAsFileTime`. **۳ تست پاس**.
- [ ] 🟠 **ماژول/پروسه — بقیه**: `GetStartupInfo, GetProcessTimes,
  GetModuleHandleEx`. تلاش: کم.
- [x] 🟠 **رجیستری** — ✅ **انجام شد در v0.14**: `RegOpenKeyEx/RegQueryValueEx/
  RegCloseKey/RegCreateKeyEx/RegSetValueEx/RegEnumKeyEx/RegEnumValue/RegDeleteKey/
  RegDeleteValue/RegQueryInfoKey/RegFlushKey` (A/W). درختِ حافظه‌ای با کلیدهای
  واقعیِ ویندوز (DirectX، Windows NT، MachineGuid، Shell Folders). فایل:
  `src/registry.rs`. **۴ تست واحد + تستِ پذیرشِ PE32 از IAT**. (پایدار روی دیسک نیست.)
- [ ] 🟠 **زمان/تایمر**: `timeGetTime, timeBeginPeriod/timeEndPeriod,
  CreateWaitableTimer, SetWaitableTimer, GetSystemTimeAsFileTime`. تلاش: کم.
- [x] 🟠 **خطا/دیباگ** — ✅ **انجام شد در v0.5**: `SetUnhandledExceptionFilter
  (ثبت و برگرداندن قبلی)، OutputDebugStringA (لاگ)، IsDebuggerPresent (=۰)،
  Get/SetLastError`. `RaiseException` به آیتم SEH در بخش «الف» منتقل شد
  چون به زنجیرهٔ exception نیاز دارد. **۱ تست پاس**.
- [x] 🟡 **محیط/مسیر** — ✅ **انجام شد در v0.14**: `GetEnvironmentVariable/
  SetEnvironmentVariable/GetEnvironmentStrings/FreeEnvironmentStrings,
  GetCurrentDirectory/SetCurrentDirectory, GetTempPath/GetTempFileName,
  GetFullPathName, GetFileAttributes(Ex), GetComputerName/GetUserName` (A/W).
  بلوکِ محیط با ۳۰ متغیرِ واقعی seed می‌شود. **۲ تست واحد**. (SearchPath هنوز نیست.)
- [x] 🟡 **کتابخانهٔ Shell/کاربر** — ✅ **انجام شد در v0.14**: `SHGetFolderPath/
  SHGetSpecialFolderPath/SHGetKnownFolderPath/PathFileExists` (CSIDL/KNOWNFOLDERID
  → پروفایلِ sandbox زیر CWD)، `CoInitialize/CoCreateInstance/CoTaskMem*/IMalloc`
  (COM پایه، CLSIDهای DirectX به کارخانه‌های نرم‌افزاری route می‌شوند)،
  `CreateFileMapping/MapViewOfFile/FlushViewOfFile`، `HeapCreate/HeapReAlloc/HeapSize`.
  فایل‌ها: `src/shell.rs`/`src/com.rs` + `dispatch_sys`. **۱۴ تست واحد + دموی GUI**.
- [ ] 🟡 **باقی‌ماندهٔ Win32**: common controls/dialogها، `FindFirstFile/FindNextFile/
  CreateDirectory`، `SetFilePointerEx/GetFileSizeEx`، رجیستری پایدار. تلاش: متوسط.

### ه) گرافیک Direct3D 9 — 🔴 بحرانی (بزرگ‌ترین شکاف)

> پایهٔ گرافیکِ نرم‌افزاری (GDI/DDraw7/D3D7) در **v0.10** و **D3D9** در
> **v0.11** پیاده و تست شد (fixed-function؛ بایت‌کدِ SM2/SM3 هنوز اجرا
> نمی‌شود). مسیرِ COM و رسترizerِ مشترک آماده است؛ ترجمهٔ کاملِ shader و
> backendِ Vulkan میزبان هنوز 🔴.

بازی تماماً روی D3D9 رندر می‌کند. این یک زیرسیستم کامل است، نه چند thunk.

- [x] 🟢 **`Direct3DCreate9` + `IDirect3D9`** (v0.11): `GetAdapterCount/GetDeviceCaps/
  CheckDeviceType/CheckDeviceFormat/GetAdapterDisplayMode/CreateDevice`.
  تلاش: زیاد.
- [x] 🟢 **`IDirect3DDevice9`** (v0.11، fixed-function): `BeginScene/EndScene/Present/Clear/
  SetRenderState/SetSamplerState/SetTexture/SetStreamSource/SetIndices/
  SetVertexDeclaration/SetFVF/DrawPrimitive(DP)/DrawIndexedPrimitive(IP)/
  SetVertexShader/SetPixelShader/SetVertexShaderConstantF/SetPixelShaderConstantF/
  CreateTexture/CreateVertexBuffer/CreateIndexBuffer/CreateRenderTarget/
  SetRenderTarget/GetRenderTargetData/StretchRect/ColorFill/Reset`.
  تلاش: **بسیار زیاد**.
- [ ] 🔴 **ترجمهٔ D3D9 → گرافیک میزبان**: نگاشت به **Vulkan** (یا OpenGL) میزبان؛
  مدیریت swapchain، depth/stencil، blend، texture formatها، mipmap، filtering.
  این همان کاری است که DXVK می‌کند. تلاش: **بسیار زیاد**.
- [ ] 🔴 **Shader Model 3.0**: کامپایل/ترجمهٔ vertex/pixel shaderهای D3D9
  (`D3DCompile`, `D3DXCompileShader`, bytecode `vs_3_0/ps_3_0`) به SPIR-V یا
  GLSL. بدون آن هیچ هندسه‌ای رندر نمی‌شود. تلاش: **بسیار زیاد**.
- [ ] 🟠 **D3DX9**: `D3DXCreateTextureFromFileInMemory(Ex)`, `D3DXLoadSurface*`,
  `D3DXCreateFont`, `D3DXMatrix*`, `D3DXVec3*`, `D3DXCompileShaderFromFile`.
  تلاش: زیاد.
- [ ] 🟠 **مدیریت VRAM و surfaceها**: `LockRect/UnlockRect`, `GetDirect3D`,
  `CreateOffscreenPlainSurface`, `UpdateTexture`, `GetBackBuffer`. تلاش: زیاد.
- [ ] 🟡 **DXGI/D3D11** (فقط اگر نسخهٔ Deathinitive بتا هدف باشد):
  `D3D11CreateDeviceAndSwapChain` و کل سطح D3D11. تلاش: بسیار زیاد. ⚪ فعلاً خارج از دامنه.

### و) صدا — Wwise — 🟠 مهم

- [ ] 🔴 **بک‌اند صوتی میزبان**: Wwise روی ویندوز از **DirectSound/WASAPI/XAudio2**
  استفاده می‌کند. باید یکی از این‌ها thunk شود و به یک بک‌اند میزبان (مثلاً
  ALSA/PulseAudio یا یک mixer نرم‌افزاری) نگاشت شود. تلاش: زیاد.
- [ ] 🟠 **`AkSoundEngine.dll`**: یا DLL واقعی بارگذاری شود (نیاز به بارگذار DLL)
  یا سطح API آن thunk شود. Wwise بانک‌های صوتی (`.bnk`) و stream دارد.
  تلاش: زیاد.
- [x] 🟢 **DirectSound/XAudio2** (v0.12، mix خشک): `IDirectSound8/CreateSoundBuffer/Play/Stop/
  SetCurrentPosition/Lock`، `IXAudio2/CreateSourceVoice/SubmitSourceBuffer/Start/GetState`.
  افکت‌ها و DirectSound3D هنوز پردازش نمی‌شوند. تلاشِ باقی‌مانده: متوسط.

### ز) ورودی — ✅ انجام شد (v0.13)

- [x] ✅ **DirectInput8**: `DirectInput8Create`, `IDirectInputDevice8` برای
  کیبورد/ماوس/جوی‌استیک (`GetDeviceState/SetDataFormat/Acquire/Poll/GetCapabilities`).
- [x] ✅ **XInput**: `XInputGetState/SetState/GetCapabilities/Enable` با fallback
  کیبورد→گیم‌پد (WASD استیک، جهت‌نما dpad، Space=A، Enter=Start).
- [x] ✅ **Raw Input و ماوس**: `RegisterRawInputDevices/GetRawInputData`,
  `GetCursorPos/SetCursorPos/ClipCursor/GetKeyboardState/GetKeyState/MapVirtualKey/capture`.
- [x] ✅ **نگاشت ورودی مرورگر→مهمان**: نمایشگر کدِ خام کلید (`/vk`)، ماوس
  (`/mouse`/`/wheel`) و گیم‌پد standard-mapping (`/pad`) را می‌فرستد؛ همه به
  `Cpu::input` snapshot و سپس همهٔ APIها وصل‌اند.
- [ ] 🟡 **باقی‌مانده**: افکت‌های force-feedback (پذیرفته ولی رندر نمی‌شوند)،
  action-map و دادهٔ buffered (تهی)، چند پدِ همزمان. تلاش: متوسط.

### ح) ویدیو — Bink — 🟡 متوسط

- [ ] 🟠 **`binkw32.dll`**: `BinkOpen/BinkDoFrame/BinkNextFrame/BinkCopyToBuffer/
  BinkSetVolume/BinkClose`. میان‌پرده‌های بازی Bink هستند. یا DLL واقعی بار
  شود یا دکدر Bink پیاده/جایگزین شود. تلاش: زیاد (دکدر) / متوسط (stub با رد کردن).
- [ ] 🟡 **مسیر رد کردن ویدیو**: برای راه‌اندازی اولیه می‌توان Bink را stub کرد
  (skip intro) تا بازی به منو برسد. تلاش: کم.

### ط) رابط کاربری — Scaleform GFx — 🟠 مهم

- [ ] 🟠 **`ScaleformGfx.dll` / `libgfx`**: منو، HUD و دیالوگ‌های بازی با
  Scaleform (Flash/ActionScript) رندر می‌شوند. نیاز به یک رندرر GFx که
  surfaceهای D3D9 بگیرد. تلاش: **بسیار زیاد** (یا استفاده از کتابخانهٔ موجود
  که خودش وابستگی دارد — با اصل «صفر وابستگی» در تضاد است).
- [ ] 🟡 **مسیر حداقلی**: stub کردن GFx برای رسیدن به gameplay بدون منو.
  تلاش: متوسط.

### ی) فیزیک — Havok — 🔴 بحرانی (به‌صورت غیرمستقیم)

- [ ] 🔴 Havok به‌صورت **کد مهمان** (DLL) اجرا می‌شود؛ پس خودش API جدا نمی‌خواهد
  اما به **x87/SSE کامل + ریسمان + حافظهٔ درست** نیاز دارد. یعنی شکاف‌های
  «الف» و «د» پیش‌نیاز مستقیم Havok هستند. تلاش: وابسته به الف/د.
- [ ] 🟡 **`havok.dll`/`hk*`**: باید به‌عنوان DLL مهمان بارگذاری شود (شکاف ب).

### ک) DRM / Steam — 🔴 بحرانی

- [ ] 🔴 **`steam_api.dll`**: `SteamAPI_Init/SteamAPI_Shutdown/SteamUser/
  SteamApps/SteamUtils/SteamRemoteStorage`. بازی بدون Steam بالا نمی‌آید
  (یا باید نسخهٔ بدون DRM هدف باشد). تلاش: متوسط تا زیاد.
- [ ] 🟠 **پوستهٔ DRM/رمزگشایی**: برخی نسخه‌ها بخش‌هایی از exe را رمزگذاری
  می‌کنند (Steam CEG). اجرای کدِ رمزگشایی‌شده نیاز به بارگذار کامل دارد.
  تلاش: زیاد. ⚪ **توجه حقوقی**: دور زدن DRM فقط برای نسخه‌های قانوناً خریداری‌شده/بدون DRM.
- [ ] 🟡 **مسیر عملی**: هدف‌گیری نسخهٔ **بدون DRM** (مثلاً GOG اگر موجود باشد)
  یا stub کردن `steam_api` با پاسخ‌های موفق. تلاش: کم تا متوسط.

### ل) پنجره و پیام — 🔴 بحرانی

- [x] 🔴 **کلاس پنجره و پیام** — ✅ **انجام شد در v0.6**: `RegisterClassExA/W,
  CreateWindowExA/W (با WM_CREATE به WndProc مهمان)، DefWindowProcA/W,
  DestroyWindow, ShowWindow, UpdateWindow, GetMessageA/W (مسدودشدن واقعی)،
  PeekMessageA/W, TranslateMessage, DispatchMessageA/W (فراخوانی WndProc از
  طریق call_guest)، PostQuitMessage, PostMessage/SendMessage, GetClientRect/
  GetWindowRect, SetWindowPos/MoveWindow, GetSystemMetrics, Set/GetWindowLong,
  Set/GetWindowText, LoadCursor/LoadIcon/SetCursor/ShowCursor, MessageBox,
  InvalidateRect/BeginPaint/EndPaint/GetDC/ReleaseDC, AdjustWindowRect,
  ClientToScreen/ScreenToClient, ChangeDisplaySettings/EnumDisplaySettings.
  ورودی صفحه‌کلید نمایشگر زنده به WM_KEYDOWN/UP/CHAR نگاشت می‌شود.
  **۲ تست + ۱ selftest (حلقهٔ کامل پیام با WndProc مهمان)**. فایل: `src/window.rs`.
- [ ] 🟠 **نگاشت پنجره به نمایشگر میزبان**: پنجرهٔ مهمان باید به همان سرور
  نمایشگر فعلی (یا یک surface Vulkan) وصل شود؛ اندازه، fullscreen، cursor.
  تلاش: متوسط.
- [ ] 🟡 **`SetWindowPos/GetClientRect/ScreenToClient/ClientToScreen/
  GetSystemMetrics/ChangeDisplaySettings`**. تلاش: کم.

### م) کارایی و مقیاس — 🟠 مهم

- [ ] 🔴 **JIT ۳۲-بیتی + SSE/x87 در JIT** (تکرار الف برای تأکید): بدون آن،
  یک بازی ۳بعدی روی مفسر ۱۸ MIPS عملاً غیرقابل بازی است. هدف: ≥۵۰۰ MIPS
  مؤثر روی کد ۳۲-بیتی. تلاش: بسیار زیاد.
- [ ] 🟠 **کش بلوک بزرگ‌تر و eviction بهتر**: بازی میلیون‌ها بلوک دارد؛
  استخر ۱۶ MiB و کش فعلی باید مقیاس بگیرد (flush هوشمند، بلوک‌های داغ).
  تلاش: متوسط.
- [ ] 🟠 **مدل ریسمان کارآمد**: زمان‌بند مهمان با quantum مناسب و همگام‌سازی
  سریع (بدون قفل سراسری گلوگاه). تلاش: زیاد.
- [ ] 🟡 **پروفایلینگ و شمارش fallback**: ابزار `simorgh profile` برای دیدن
  کدام opcode/API بیش‌ترین fallback را دارد. تلاش: کم.

---

## ۴. ماتریس اولویت (چه چیزی اول؟)

| # | شکاف | شدت | تلاش | پیش‌نیاز |
|---|---|---|---|---|
| 1 | x87 FPU + SSE کامل (مفسر) | 🔴 | زیاد | x87 ✅ (v0.5)؛ SSE بسته‌ای ✅ (v0.9) |
| 2 | بارگذاری DLL + relocation + TLS | 🔴 | زیاد | relocation ✅ (v0.5)؛ DLL ✅ (v0.7)؛ TLS ✅ (v0.15) |
| 3 | فایل I/O + ماژول/پروسه | 🔴 | زیاد | هستهٔ فایل + sysinfo ✅ (v0.5)؛ فهرست پوشه مانده |
| 4 | ریسمان + همگام‌سازی | 🔴 | بسیار زیاد | ✅ v0.6 (cooperative) |
| 5 | SEH + سگمنت/TEB/PEB | 🔴 | زیاد | ✅ v0.6 (x86؛ جدولی x64 مانده) |
| 6 | JIT ۳۲-بیتی (+SSE/x87) | 🔴 | بسیار زیاد | ✅ v0.8 (x86) + v0.9 (SSE)؛ x87 مانده |
| 7 | پنجره/پیام + نگاشت نمایشگر | 🔴 | زیاد | ✅ v0.6 (user32 + ورودی) |
| 8 | Direct3D9 → Vulkan + SM3.0 | 🔴 | بسیار زیاد | 2,4,7 |
| 9 | صدا (Wwise→بک‌اند میزبان) | 🟠 | زیاد | 4 |
| 10 | ورودی (DInput/XInput/ماوس) | 🟠 | متوسط | 7 |
| 11 | Bink + Scaleform (یا stub) | 🟠 | زیاد | 8 |
| 12 | Steam/DRM (یا نسخهٔ بدون DRM) | 🔴 | متوسط | 2 |

**وابستگی کلیدی:** ردیف‌های ۱ تا ۷ «زیرساخت» هستند و باید قبل از گرافیک (۸)
 کامل شوند؛ گرافیک خودش بزرگ‌ترین تک‌قلم است و به ۲/۴/۷ وابسته است.

---

## ۵. نقشهٔ راه فازبندی‌شده (پیشنهادی)

**فاز A — بالا آمدن پروسه (بدون گرافیک):** x87/SSE، بارگذار DLL/relocation/TLS،
فایل I/O، ریسمان/همگام‌سازی، SEH/TEB، پنجره/پیامِ حداقلی، stub کردن
Steam/Bink/Scaleform. **هدف:** رسیدن به نقطه‌ای که exe بازی crash نکند و به
حلقهٔ اصلی برسد (لاگِ APIهای صدا‌زده‌شده).

**فاز B — تصویر:** Direct3D9 روی Vulkan، ترجمهٔ shader SM3.0، D3DX،
swapchain و نگاشت به نمایشگر زنده. **هدف:** اولین فریمِ واقعیِ بازی (حتی
با نرخ فریم پایین).

**فاز C — تعامل و صدا:** ورودی کامل (DInput/XInput/ماوس)، Wwise→بک‌اند صوتی،
Bink واقعی (یا skip)، Scaleform واقعی (یا منوی حداقلی). **هدف:** منو + gameplay
با صدا و ورودی.

**فاز D — کارایی:** JIT ۳۲-بیتی با SSE/x87، کش مقیاس‌پذیر، زمان‌بند ریسمان
کارآمد، پروفایلینگ. **هدف:** ≥۳۰ FPS قابل بازی روی سخت‌افزار میزبان مناسب.

**فاز E — سازگاری:** رفع crashهای موردی، savegame، تنظیمات، fullscreen،
نسخه‌های مختلف (اصلی/Deathinitive). **هدف:** تجربهٔ کامل.

---

## ۶. نتیجهٔ صادقانه

اجرای Darksiders 2 در مقیاسِ **چند زیرسیستم کامل** است: یک رندرر D3D9→Vulkan
با ترجمهٔ shader (کارِ DXVK)، یک مدل ریسمان/SEH (کارِ Wine)، بارگذار DLL،
صدا، ویدیو، UI و DRM. این **صدها هزار خط کد و سال‌ها کار** است — همان دلیلی
که Wine پس از ۳۰ سال هنوز کامل نیست.

مسیرِ واقع‌بینانه با حفظ اصلِ «یک چیزِ واحدِ Rust»:

1. **کوچک کردن هدف**: ابتدا یک بازی/دموی **۳۲-بیتیِ سادهٔ D3D9** (یا یک بنچمارک
   گرافیکی) را هدف بگیرید، نه یک AAA کامل. هر فازِ بالا یک نقطهٔ عطفِ قابل‌سنجش است.
2. **استفادهٔ الگویی (نه وابستگی)**: معماری DXVK/Wine/FEX را الگو بگیرید ولی
   پیاده‌سازی بومی بماند؛ یا برای شتاب، یک مسیرِ «پل به کتابخانهٔ میزبان»
   (مثل خودِ DXVK) را به‌عنوان یک backend اختیاری بپذیرید — که آگاهانه از اصل
   صفر-وابستگی فاصله می‌گیرد و باید تصمیمِ کاربر باشد.
3. **سنجش‌پذیری**: هر فاز باید یک آزمون end-to-end داشته باشد (مثل تست رندر
   بازی فعلی) تا پیشرفت واقعی بماند، نه ادعا.

**جمع‌بندی:** سیمرغِ v0.6 حالا x87 کامل، base relocation، فایل I/O،
**ریسمان/همگام‌سازی، SEH x86، TEB/PEB و پنجره/پیام** دارد (۱۰۵ تست پاس،
JIT ~۱۲۳۹ MIPS) — ردیف‌های ۱ تا ۵ و ۷ ماتریس (هستهٔ فاز A). برای اجرای یک
بازی واقعیِ قدیمی مثل **Project IGI (2000، D3D7)** حالا زیرساخت CPU/حافظه/
ریسمان/پنجره مهیاست؛ گام بعدی **بارگذاری DLL و Direct3D7→گرافیک میزبان** است
(بخش «نقشهٔ IGI» در پایین). برای Darksiders 2 هنوز بارگذار DLL، JIT ۳۲-بیتی
و Direct3D9→Vulkan مانده. این سند فهرستِ کارِ آمادهٔ تبدیل به issue/مرحله است.
