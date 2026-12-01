# تحلیل شکاف: اجرای Darksiders 2 روی سیمرغ

> این سند یک **فهرست actionable از نواقص** است: چه چیزهایی باید به سیمرغ اضافه
> شود تا بتواند یک بازی تجاریِ واقعی مثل **Darksiders II** (نسخهٔ ۲۰۱۲، PC) را
> اجرا کند. هر شکاف با **شدت**، **وابستگی** و **تخمین تلاش** علامت‌گذاری شده تا
> بشود آن را به issue/مرحله تبدیل کرد. مبنای تحلیل، کدِ فعلی مخزن (v0.4) است.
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

## ۲. مبنای فعلی سیمرغ (v0.4)

آنچه **هست** (تا صادقانه شکاف را نسبت به آن بسنجیم):

- مفسر x86-64/x86 با زیرمجموعهٔ SSE2 (اسکالر + چند عملگر بسته‌ای)؛ JIT بلوکی
  فقط برای **حالت ۶۴-بیتی** و فقط دستورهای **صحیح/منطقی** (بدون SSE/x87).
- بارگذار PE: تحلیل هدر/بخش/import و ساخت IAT؛ **فقط خودِ exe** بار می‌شود.
- ۲۱ thunk ویندوزی: `WriteFile, ExitProcess, Get/SetLastError, GetStdHandle,
  VirtualAlloc/Free, GetModuleHandleA/W, GetProcessHeap, HeapAlloc/Free,
  QueryPerformanceCounter/Frequency, GetTickCount(64), Sleep, GetAsyncKeyState`
  + افزونهٔ نمایشگر `SimorghInit/Present/GetKeys`.
- پل syscall: فقط `write / exit / alloc`.
- نمایشگر زندهٔ فریم‌بافر نرم‌افزاری (canvas مرورگر) — مخصوص دموی داخلی.

آنچه **نیست** (در یک نگاه): x87، سگمنت/TEB/PEB واقعی، SEH، ریسمان، relocation،
بارگذاری DLL، TLS، منابع PE، فایل/رجیستری/همگام‌سازی، Direct3D، صدا، ورودیِ
کامل، ویدیو، Scaleform، Steam، پنجره/پیام.

---

## ۳. فهرست نواقص (دسته‌بندی‌شده)

### الف) پردازنده و ISA — 🔴 بحرانی

بازی ۳۲-بیتی است و موتور Phoenix/Havok به‌شدت از ممیز شناور استفاده می‌کند.

- [ ] 🔴 **x87 FPU کامل** (`D8–DF`): پشتهٔ `ST(0)..ST(7)`، `FLD/FST/FSTP/FILD/
  FISTP/FADD/FSUB/FMUL/FDIV/FSQRT/FCOM/FUCOM/FCHS/FABS/FXCH/FLDZ/FLD1/F2XM1/
  FYL2X/FSCALE/FRNDINT/FNSTCW/FLDCW/FNSTSW/FNCLEX` و حالت‌های گردکردن.
  امروز **هیچ‌کدام** پیاده نیست (کد فعلی فقط SSE2 دارد). بدون x87، اولین
  محاسبهٔ فیزیکی/انیمیشن بازی crash می‌کند. تلاش: **زیاد**.
- [ ] 🔴 **SSE/SSE2/SSE3 کامل‌تر**: عملگرهای بسته‌ای `MULPS/MULPD/ADDPS/…`،
  `SHUFPS/SHUFPD/UNPCK*`, `MOVAPS/MOVUPS/MOVDQA/MOVDQU`, `CVTPS2PI/CVTPI2PS`,
  `RSQRTSS/RCPSS`, `MAXPS/MINPS`, `CMPPS/CMPPD` با مقایسه‌های بسته‌ای،
  `PEXTRW/PINSRW`, `PSLL*/PSRL*/PSRA*`, `PACKSS*/PUNPCK*`. Havok و رندرِ نرم‌افزاری
  به این‌ها نیاز دارند. تلاش: **زیاد**.
- [ ] 🟠 **SSSE3/SSE4.1** (احتمالی در کتابخانه‌های میانی): `PSHUFB`, `PTEST`,
  `BLEND*`, `ROUNDPS`, `DPPS`. تلاش: متوسط.
- [ ] 🔴 **JIT حالت ۳۲-بیتی**: امروز `run_jit` برای `mode != 64` به مفسر
  برمی‌گردد (`src/jit.rs:827`). بازی ۳۲-بیتی است ⇒ کل بازی روی مفسرِ ~۱۸ MIPS
  اجرا می‌شود که برای یک بازی ۳بعدی **بسیار کند** است. باید JIT x86→x86-64
  (با نگاشت ثبات‌های ۳۲-بیتی و ماسک آدرس) ساخته شود. تلاش: **زیاد**.
- [ ] 🟠 **JIT برای SSE/x87**: حتی پس از افزودن به مفسر، مسیر داغِ بازی باید
  در JIT هم پوشش داده شود وگرنه fallback زیاد، FPS را نابود می‌کند. تلاش: زیاد.
- [ ] 🟠 **سگمنت‌ها و TEB/PEB واقعی**: `FS:[0]` (زنجیرهٔ SEH)، `FS:[0x18]`
  (TEB)، `FS:[0x30]` (PEB)، `GS` در x64. امروز فقط یک صفحهٔ PEB صفرشده داده
  می‌شود. `mov eax, fs:[0x18]` و دسترسی به `NtTib` باید کار کند. تلاش: متوسط.
- [ ] 🔴 **SEH / exceptions**: `__try/__except`، زنجیرهٔ `FS:[0]`،
  `RtlDispatchException`، `RaiseException`، و تبدیل خطاهای میزبان (SIGSEGV)
  به exception مهمان. بازی‌های ویندوزی برای crash-handling و حتی مسیر عادی
  از SEH استفاده می‌کنند. تلاش: **زیاد**.
- [ ] 🟡 **دستورهای متفرقه**: `CPUID` با برگ‌های واقعی (ویژگی‌های SSE/x87 را
  گزارش کند)، `RDTSC` با زمان واقعی، `XGETBV`, `FXSAVE/FXRSTOR`, `LDMXCSR/
  STMXCSR`, `MFENCE/SFENCE/LFENCE`, `CMPXCHG16B`, `MOVBE`. تلاش: کم تا متوسط.

### ب) بارگذار PE — 🔴 بحرانی

- [ ] 🔴 **اعمال Base Relocation**: امروز `reloc_rva` خوانده ولی دور ریخته
  می‌شود (`let _ = reloc_rva;` در `src/pe.rs`). اگر تصویر در base ترجیحی بار
  نشود (که برای DLLها و ASLR رایج است)، همهٔ اشاره‌گرهای مطلق خراب می‌شوند.
  باید جدول `.reloc` پیمایش و `IMAGE_REL_BASED_HIGHLOW` (۳۲-بیتی) اعمال شود.
  تلاش: متوسط.
- [ ] 🔴 **بارگذاری DLL و وابستگی‌ها**: بازی به `d3d9.dll, d3dx9_*.dll,
  steam_api.dll, binkw32.dll, AkSoundEngine.dll, ScaleformGfx.dll, havok.dll,
  msvcr*.dll, msvcp*.dll` و… نیاز دارد. امروز **فقط exe** بار می‌شود. باید یک
  بارگذار DLL با نگاشت بخش‌ها، `DllMain(DLL_PROCESS_ATTACH)`، و ترتیب
  وابستگی ساخته شود (یا هر DLL به لایهٔ thunk نگاشت شود). تلاش: **زیاد**.
- [ ] 🔴 **`LoadLibrary`/`GetProcAddress`/`FreeLibrary`**: بارگذاری پویا در
  زمان اجرا (بازی‌ها برای plugin/DRM زیاد استفاده می‌کنند). تلاش: متوسط.
- [ ] 🟠 **TLS (Thread Local Storage)**: directory[9]، callbackهای
  `TLS_PROCESS_ATTACH` (CRT از آن استفاده می‌کند)، و `TlsAlloc/TlsGetValue/
  TlsSetValue`. تلاش: متوسط.
- [ ] 🟠 **منابع PE (`.rsrc`)**: directory[2] — آیکون، منو، رشته‌ها، نسخه،
  manifest. `LoadString/LoadIcon/FindResource/LoadResource`. تلاش: متوسط.
- [ ] 🟡 **Delay-load imports** (directory[13]) و **Bound imports** (directory[1]).
  تلاش: کم.
- [ ] 🟠 **پرچم LAA و فضای آدرس بزرگ**: بازی ۳۲-بیتی با `/LARGEADDRESSAWARE`
  تا ~۳–۴ GB آدرس می‌خواهد. مدل حافظهٔ فعلی تُنُک است ولی باید `image_base`
  و تخصیص‌ها در فضای ۳۲-بیتیِ بالا (نه فقط `0x2000_0000`) مدیریت شوند و
  `HeapAlloc`های بزرگ پاسخ بگیرند. تلاش: متوسط.
- [ ] 🟡 **CRT/MSVC runtime**: بازی با MSVC ساخته شده؛ `msvcr100.dll`/
  `msvcp100.dll` (یا مشابه) باید یا thunk شوند یا بارگذاری. تلاش: متوسط.

### ج) مدیریت حافظه — 🟠 مهم

- [ ] 🔴 **`VirtualProtect`/`VirtualQuery`**: تغییر مجوز صفحه (R/W/X) و پرس‌وجو.
  امروز همهٔ صفحه‌ها ضمنی R/W/X هستند؛ بازی‌ها و DRM روی مجوزها تکیه دارند.
  تلاش: متوسط.
- [ ] 🟠 **Guard pages و تشخیص سرریز پشته**: `PAGE_GUARD`، `SetThreadStackGuarantee`.
  تلاش: کم.
- [ ] 🟠 **Memory-mapped files**: `CreateFileMapping/MapViewOfFile/UnmapViewOfFile`
  — برای بارگذاری سریع assetهای چندگیگابایتی. تلاش: متوسط.
- [ ] 🟡 **`VirtualAlloc` با `MEM_RESERVE`/`MEM_COMMIT` جداگانه، `MEM_RELEASE`،
  `MEM_RESET`** و آدرس‌دهی `lpAddress` ثابت. تلاش: کم.
- [ ] 🟡 **Heapهای متعدد و `HeapReAlloc/HeapSize/HeapValidate`**. تلاش: کم.

### د) سطح Win32 هسته — 🔴 بحرانی

بازی صدها API صدا می‌زند؛ امروز فقط ۲۱ تا هست. مهم‌ترین‌های غایب:

- [ ] 🔴 **فایل I/O**: `CreateFileA/W, ReadFile, WriteFile(کامل), SetFilePointer(Ex),
  GetFileSize(Ex), FlushFileBuffers, CloseHandle, GetFileAttributesEx,
  FindFirstFile/FindNextFile, CreateDirectory, GetFileInformationByHandle`.
  بازی ~۲۰ GB asset را از آرشیوها می‌خواند. تلاش: **زیاد**.
- [ ] 🔴 **ریسمان و همگام‌سازی**: `CreateThread, _beginthreadex, ExitThread,
  WaitForSingleObject/MultipleObjects, CreateEvent/SetEvent/ResetEvent,
  CreateMutex, CreateSemaphore, InitializeCriticalSection/Enter/Leave/
  DeleteCriticalSection, InterlockedCompareExchange/Increment/Exchange,
  SleepEx, SwitchToThread, TlsAlloc`. موتور Phoenix و Havok و Wwise همه
  چندریسمانی‌اند. **مدل ریسمان مهمان** (چند Cpu با حافظهٔ مشترک + زمان‌بند)
  باید ساخته شود. تلاش: **بسیار زیاد**.
- [ ] 🔴 **ماژول/پروسه**: `GetModuleFileName, GetCommandLine, GetStartupInfo,
  GetCurrentProcess/Thread, GetProcessTimes, GetSystemInfo, GetVersionEx,
  IsProcessorFeaturePresent, GetModuleHandleEx`. تلاش: متوسط.
- [ ] 🟠 **رجیستری**: `RegOpenKeyEx, RegQueryValueEx, RegCloseKey, RegCreateKeyEx`
  (برای تنظیمات و مسیر نصب). تلاش: متوسط.
- [ ] 🟠 **زمان/تایمر**: `timeGetTime, timeBeginPeriod/timeEndPeriod,
  CreateWaitableTimer, SetWaitableTimer, GetSystemTimeAsFileTime`. تلاش: کم.
- [ ] 🟠 **خطا/دیباگ**: `SetUnhandledExceptionFilter, RaiseException,
  OutputDebugString, IsDebuggerPresent, GetLastError(کامل)`. تلاش: کم.
- [ ] 🟡 **محیط/مسیر**: `GetEnvironmentVariable, GetCurrentDirectory,
  SetCurrentDirectory, GetTempPath, SearchPath, GetFullPathName`. تلاش: کم.
- [ ] 🟡 **کتابخانهٔ Shell/کاربر**: `SHGetFolderPath, SHGetKnownFolderPath,
  GetUserName, GetComputerName` (برای ذخیرهٔ savegame). تلاش: کم.

### ه) گرافیک Direct3D 9 — 🔴 بحرانی (بزرگ‌ترین شکاف)

بازی تماماً روی D3D9 رندر می‌کند. این یک زیرسیستم کامل است، نه چند thunk.

- [ ] 🔴 **`Direct3DCreate9` + `IDirect3D9`**: `GetAdapterCount/GetDeviceCaps/
  CheckDeviceType/CheckDeviceFormat/GetAdapterDisplayMode/CreateDevice`.
  تلاش: زیاد.
- [ ] 🔴 **`IDirect3DDevice9`**: `BeginScene/EndScene/Present/Clear/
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
- [ ] 🟡 **DirectSound3D/XAudio2**: `IDirectSound8/CreateSoundBuffer/Play/Stop/
  SetCurrentPosition`, `IXAudio2/CreateSourceVoice/SubmitSourceBuffer`. تلاش: زیاد.

### ز) ورودی — 🟠 مهم

- [ ] 🟠 **DirectInput8**: `DirectInput8Create`, `IDirectInputDevice8` برای
  کیبورد/ماوس/گیم‌پد (`GetDeviceState/SetDataFormat/Acquire/Poll`). تلاش: متوسط.
- [ ] 🟠 **XInput**: `XInputGetState/XInputSetState` برای کنترلر Xbox 360.
  تلاش: کم تا متوسط.
- [ ] 🟡 **Raw Input و ماوس**: `RegisterRawInputDevices/GetRawInputData`,
  `GetCursorPos/SetCursorPos/ShowCursor/ClipCursor`, `GetKeyboardState`.
  تلاش: کم.
- [ ] 🟡 **نگاشت ورودی مرورگر→مهمان**: نمایشگر فعلی فقط ۶ کلید دارد؛ باید
  ماوس، کلیک، اسکرول و گیم‌پد به لایهٔ ورودی وصل شوند. تلاش: متوسط.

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

- [ ] 🔴 **کلاس پنجره و پیام**: `RegisterClassEx, CreateWindowEx, DefWindowProc,
  PeekMessage/GetMessage/TranslateMessage/DispatchMessage, ShowWindow,
  UpdateWindow, SetWindowLong/GetWindowLong, DestroyWindow`. حلقهٔ پیام ویندوز
  قلب هر بازی Win32 است. تلاش: زیاد.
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
| 1 | x87 FPU + SSE کامل (مفسر) | 🔴 | زیاد | — |
| 2 | بارگذاری DLL + relocation + TLS | 🔴 | زیاد | — |
| 3 | فایل I/O + ماژول/پروسه | 🔴 | زیاد | — |
| 4 | ریسمان + همگام‌سازی | 🔴 | بسیار زیاد | 1,3 |
| 5 | SEH + سگمنت/TEB/PEB | 🔴 | زیاد | 1 |
| 6 | JIT ۳۲-بیتی (+SSE/x87) | 🔴 | بسیار زیاد | 1 |
| 7 | پنجره/پیام + نگاشت نمایشگر | 🔴 | زیاد | 3 |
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

**جمع‌بندی:** سیمرغِ امروز (v0.4) یک پایهٔ سالم و سریع برای برنامه‌های سادهٔ
x64/x86 و یک دموی نرم‌افزاری ۱۲۰ فریمی است. برای Darksiders 2، شکاف‌های بالا
(به‌ویژه x87/SSE، بارگذار DLL، ریسمان/SEH، JIT ۳۲-بیتی و Direct3D9) باید
پر شوند. این سند همان فهرستِ کارِ آمادهٔ تبدیل به issue/مرحله است.
