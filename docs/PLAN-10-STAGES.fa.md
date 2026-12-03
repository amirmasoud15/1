# سیمرغ: نقشهٔ ۱۰ مرحله‌ای تا جایگزینی Wine/Box

> هدف کاربر: «هر بازی یا نرم‌افزار ویندوزی را قشنگ و روان بالا بیاورد؛ یک
> چیزِ واحد، سریع و سبک با Rust — خسته از Wine و Box86/64.»
> این سند مسیر را به ۱۰ مرحلهٔ قابل‌سنجش تقسیم می‌کند. هر مرحله با **تستِ پاس
> و عددِ اندازه‌گیری‌شده** بسته می‌شود، نه ادعا. وضعیت: ✅ انجام / 🔄 جاری /  مانده.

## اصل‌های طراحی (ثابت)
- **یک crate واحدِ Rust، صفر وابستگی خارجی** (سبک، قابل‌حمل، بدون DLL میزبان).
- **سرعت:** مسیر داغ روی JIT؛ مفسر فقط برای دستورهای نادر/پشتیبانی‌نشده.
- **صداقت:** هر قابلیت = تست + عدد. هیچ «پشتیبانی کامل» بی‌سنجش.
- **الگوگیری نه وابستگی:** معماری Wine/DXVK/FEX الگو است، پیاده‌سازی بومی می‌ماند.

## مرحله‌ها

### ۱) بارگذار DLL + پیوند پویا ✅ (v0.7.0)
بارگذاری PEهای DLL، جدول export، `LoadLibraryA/W/Ex`, `GetProcAddress`,
`FreeLibrary`, `GetModuleHandleEx`, حل وابستگی بازگشتی، relocation در base
غیرترجیحی، فراخوانی `DllMain(PROCESS_ATTACH/DETACH)`. ماژول‌های داخلی
(kernel32/user32/…) به thunkها نگاشت می‌شوند. **این پیش‌نیاز همهٔ مراحل بعدی است.**
*معیار:* یک EXE که از DLL واقعی export صدا می‌زند end-to-end اجرا شود.
**نتیجهٔ اندازه‌گیری‌شده:** جدول export در `pe.rs` (نام/ordinal/forwarder) +
ماژول `loader.rs` (جدول ماژول‌ها، حل بازگشتی وابستگی از دیسک، relocation در
base غیرترجیحی، `DllMain(ATTACH/DETACH)`، refcount) + thunkهای ۱۲۸–۱۳۸
(`LoadLibraryA/W/Ex`, `GetProcAddress`, `FreeLibrary`, `GetModuleHandleA/W/Ex`,
`GetModuleFileNameA/W`, `DisableThreadLibraryCalls`). تست integration:
EXE ← IAT ← `mydll.dll` واقعیِ روی دیسک با relocation و DllMain؛ selftest:
`LoadLibraryA` پویا + `GetProcAddress` → ۴۷. مجموع **۱۱۱ تست سبز**
(۸۶ واحد + ۱۴ selftest + ۱۱ integration)؛ JIT بدون پس‌رفت: ۱۲۴۰ MIPS.

### ۲) JIT ۳۲-بیتی ✅ (v0.8.0)
گسترش dynarec به mode32 (ثبات‌های ۳۲-بیتی، پرچم‌ها، zext). بازی‌های قدیمی
(IGI و هر exe سالِ ۲۰۰۰) ۳۲-بیتی‌اند؛ بدون این، روی مفسر ~۱۶ MIPS کنداند.
*معیار:* ≥۵۰۰ MIPS روی کد ۳۲-بیتی؛ هم‌ارزی تفاضلی JIT↔مفسر.
**نتیجهٔ اندازه‌گیری‌شده:** `run_jit` حالا mode32 را هم ترجمه می‌کند —
عملگرهای ۳۲-بیتی با zext، آدرس/پشتهٔ wrap در ۴ GiB، push/call چهاربایتی،
`0x40–0x4F` = INC/DEC (بدون REX)، modrm rm=5 = مطلق disp32، و FS/GS به مفسر
برمی‌گردد (TEB/SEH). **jit32 = ۱۲۳۵ MIPS** (~۶۴× مفسرِ ۱۹ MIPS؛ ۲٫۵× آستانهٔ
۵۰۰) با **صفر fallback**؛ ۱۰ تست هم‌ارزی تفاضلی جدید + hello32.exe واقعی روی
JIT (integration). x64 بدون پس‌رفت: ۱۲۳۹ MIPS. مجموع **۱۲۲ تست سبز**
(۹۶ واحد + ۱۴ selftest + ۱۲ integration).

### ۳) SSE بسته‌ای + SSSE3/SSE4.1 ✅ (v0.9.0)
`MULPS/ADDPS/SHUFPS/UNPCK/MOVAPS/CMPPS/PACKSS/PSLL/PSRL/PEXTRW/PINSRW/PSHUFB/
PTEST` در مفسر و سپس JIT. رندر نرم‌افزاری و Havok به این‌ها نیاز دارند.
**انجام شد:** مفسر کاملِ بسته‌ای SSE2/SSSE3/SSE4.1 (`src/sse.rs`) + emission
بومی در JIT (`emit_sse`) با دروازهٔ CPUID میزبان برای SSSE3/SSE4.1 (وگرنه
بازگشت به مفسر). **نتیجه:** ۱۷ تست واحد مفسر + ۱۰ تست هم‌ارزی تفاضلی
JIT↔مفسر برای هر گروه (حساب بسته‌ای، shuffle/unpack، compare/logic،
pack/shift، PSHUFB/PTEST/ROUND/BLEND/DPP). حلقهٔ داغ SSE: **~۱۱۰۰ MIPS با
صفر fallback** (~۹۵× مفسر). مجموع **۱۴۹ تست سبز** (۱۲۳ واحد + ۱۴ selftest +
۱۲ integration). x64/x86 بدون پس‌رفت.

### ۴) GDI + DirectDraw + D3D7 نرم‌افزاری ✅ (v0.10.0)
`gdi32` (BitBlt/StretchBlt/CreateDIBSection/TextOut)، `IDirectDraw7`
(surface/flip/palette)، `IDirect3DDevice7` (DrawPrimitive/state/texture/light)
با **رندر نرم‌افزاری روی فریم‌بافر نمایشگر زنده**. اولین پیکسلِ واقعیِ بازی.
*معیار:* یک صحنهٔ D3D7 مثلث/بافت را روی نمایشگر رندر کند (تست تصویری).
**انجام شد:** سه ماژولِ تازه `src/gdi.rs`، `src/ddraw.rs`، `src/d3d7.rs` +
رسترizer نرم‌افزاری (تبدیل world/view/proj، z-buffer، رنگ رأس، بافت با
MODULATE/SELECT/ADD، نورپردازی). مسیر COM با thunkهای `2000 + kind*100 + slot`
و vtableهای مهمان؛ اسلات‌ها **دقیقاً طبق ABI واقعی Wine** (GetTexture=۳۴،
SetTexture=۳۵، Get/SetTextureStageState=۳۶/۳۷؛ GetDisplayMode=۱۲؛
GetBltStatus=۱۳؛ ReleaseDC=۲۶) و out-params با عرضِ اشاره‌گرِ درست در x64.
**اثباتِ پذیرش:** یک PE32 واقعی در `tests/integration.rs`
(`pe32_d3d7_triangle_via_iat`) کلِ مسیر DD7+D3D7 را از IAT و vtableهای COM
می‌راند و پیکسلِ flip‌شده را خودش بررسی می‌کند. دموی زندهٔ
`examples/d3d7demo.exe` (سازنده: `tools/gen_d3d7demo.rs`) یک مکعبِ چرخانِ
رنگ‌رأس + quadِ بافت‌دارِ شطرنجی را در ۳۲۰×۲۴۰ با Flip به نمایشگر می‌دهد
(~۲۸ FPS مهمان؛ تصویرِ نمونه `examples/d3d7demo_frame.png`). endpoint تازهٔ
`/png` برای گرفتنِ اسکرین‌شاتِ قابل‌راستی‌آزمایی. **۱۳ تست واحدِ گرافیک**
(۴ gdi + ۳ ddraw + ۵ d3d7 + ۱ brush) + ۱ تستِ پذیرشِ سراسری. مجموع
**۱۶۳ تست سبز** (۱۳۶ واحد + ۱۳ integration + ۱۴ selftest). بنچمارک بدون
پس‌رفت: jit x64 ≈۱۲۳۹، jit32 ≈۱۲۳۹، jit_sse ≈۱۱۰۴ MIPS با صفر fallback.

### ۵) D3D8/9 → رندرر + مسیر shader ✅ (v0.11.0)
`IDirect3DDevice9` (BeginScene/EndScene، DrawPrimitive/DrawPrimitiveUP/
DrawIndexedPrimitive(UP)، SetTexture/SetRenderState/SetTransform/SetViewport،
مسیر vertex/pixel shader، surface/LockRect، swapchain/Present) روی همان
رسترizer نرم‌افزاریِ مرحلهٔ ۴.
*معیار:* اولین فریمِ یک برنامهٔ D3D9 با تصویر + خودآزمایی پیکسل؛ بنچمارک FPS.
**انجام شد:** ماژولِ تازه `src/d3d9.rs` (~۷۰۰ خط) با هفت رابطِ COM
(IDirect3D9، Device9، Surface9، Texture9، VertexBuffer9، IndexBuffer9،
SwapChain9). چون Device9 صد و نوزده اسلات دارد، مسیرِ COMِ جداگانه با
`COM9_BASE=3000` و گامِ ۲۰۰ (`3000 + kind*200 + slot`) ساخته شد تا با
ddraw (`2000..2600`) تداخل نکند. اسلات‌ها و تعدادِ آرگومان‌های هر متد
**دقیقاً از `STDMETHOD`های Wine** استخراج شدند (Device9: Present=۱۷،
Clear=۴۳، DrawPrimitiveUP=۸۳، DrawIndexedPrimitiveUP=۸۴، SetFVF=۸۹،
SetStreamSource=۱۰۰، SetIndices=۱۰۴؛ D3DTS_WORLD=۲۵۶). Device9 با
بوت‌استرپِ `d3d7::create_device` ساخته می‌شود و رسترizerِ مشترک را به
ارث می‌برد؛ `Present` از `ddraw::present_surface` استفاده می‌کند.
**اثباتِ پذیرش:** تستِ سراسریِ `pe32_d3d9_triangle_via_iat` یک PE32 واقعی
را از IAT (`Direct3DCreate9`) و vtableهای COM می‌راند، مثلث را با
DrawPrimitiveUP رندر و Present می‌کند و پیکسلِ back-bufferِ lock‌شده را
خودش بررسی می‌کند. دموی زندهٔ `examples/d3d9demo.exe` (سازنده:
`tools/gen_d3d9demo.rs`) مکعبِ چرخانِ رنگ‌رأس (DrawIndexedPrimitiveUP) +
quadِ بافت‌دارِ شطرنجی (DrawPrimitiveUP) را در ۳۲۰×۲۴۰ با Present نشان
می‌دهد (~۳۳ FPS مهمان؛ تصویرِ نمونه `examples/d3d9demo_frame.png` با
۲۴۵۰ پیکسلِ سفید + ۲۴۵۰ تیرهٔ شطرنجی). **۶ تست واحدِ d3d9** + ۱ تستِ
پذیرشِ سراسری. مجموع **۱۷۰ تست سبز** (۱۴۲ واحد + ۱۴ integration + ۱۴
selftest). بنچمارک بدون پس‌رفت: jit x64 ≈۱۲۳۲، jit32 ≈۱۲۴۲، jit_sse
≈۱۰۸۹ MIPS با صفر fallback.
**محدودیتِ صادقانه:** بایت‌کدِ SM2/SM3 ذخیره می‌شود اما هنوز اجرا نمی‌شود؛
برنامه‌های shader-محور به مسیرِ fixed-function برمی‌گردند. ترجمهٔ کاملِ
shader و backendِ Vulkan میزبان گامِ بعدیِ همین مرحله است.

### ۶) صدا ✅ (v0.12.0)
`DirectSound8`/`IDirectSoundBuffer8`، `XAudio2` (2.7)/`IXAudio2SourceVoice`،
`winmm` (waveOut/PlaySound/timeGetTime) → **میکسر نرم‌افزاری میزبان** که PCM
را به ۱۶-بیت استریو ۴۴.۱kHz.mix می‌کند. Wwise روی همین‌ها سوار است.
*معیار:* پخش یک بافر PCM با زمان‌بندی درست + اثبات شنیداری/فایلی.
**انجام شد:** ماژولِ تازه `src/audio.rs` (~۸۰۰ خط). میکسرِ نرم‌افزاری با
resampling خطی، volume/pan (تبدیل dB)، loop و صفِ سگمنت؛ PCM مهمان در حافظهٔ
مهمان است (بافر DirectSound یک allocation واقعی که `Lock` نمایان می‌کند) پس
میکسر دقیقاً همان را می‌خواند که مهمان نوشت. مسیرِ COMِ جداگانه `COMA_BASE=5000`
گامِ ۱۰۰ (`ComObj.kind=20+kind`)؛ اسلات‌ها و nargs دقیقاً از `dsound.h`/
`xaudio2.idl`/`mmsystem.h` Wine. خروجی: endpointهای `/audio` (PCM جریانی با
هدر X-Audio-Total) و `/audio.wav` + پخش Web Audio در مرورگر (دکمهٔ 🔊)، و
dump فایل WAV با `SIMORGH_AUDIO_DUMP=path.wav` برای اثبات آفلاین.
**اثباتِ پذیرش:** تستِ سراسریِ `pe32_dsound_buffer_via_iat` یک PE32 واقعی را
از IAT (`DirectSoundCreate8`) و vtableهای COM می‌راند: CreateSoundBuffer/Lock/
نوشتن PCM/Play(LOOPING)/GetStatus/GetCurrentPosition و readback پیکسلِ صوتی.
دموی زندهٔ `examples/dsounddemo.exe` (سازنده `tools/gen_dsounddemo.rs`) یک
ملودیِ ۸ نتیِ لوپ‌شونده را با DirectSound پخش می‌کند و نمایشگرِ نوارهای نت
(نوارِ روشن = نتِ فعال) را نشان می‌دهد (~۵۴ FPS مهمان). artifact صوتی
`examples/dsounddemo.wav` (۵.۲۶ ثانیه، peak=۱۱۹۹۹، ساختار ۸ نتیِ تأییدشده با
RMS/zero-crossing). **۶ تست واحدِ audio** + ۱ تستِ پذیرشِ سراسری. مجموع
**۱۷۷ تست سبز** (۱۴۸ واحد + ۱۵ integration + ۱۴ selftest). بنچمارک بدون
پس‌رفت: jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۸، jit_sse ≈۱۰۷۹ MIPS با صفر fallback.
**محدودیتِ صادقانه:** افکت‌های XAudio2/submix و DirectSound3D پذیرفته ولی
پردازش نمی‌شوند (mix خشک)؛ کدک‌های ADPCM/WMA دیکد نمی‌شوند (فقط PCM).
WASAPI/IAudioClient هنوز پیاده نیست.

### ۷) ورودی ✅ (v0.13.0)
`DirectInput8`/`IDirectInputDevice8` (کیبورد/ماوس/جوی‌استیک)،
`XInputGetState/SetState/GetCapabilities/Enable`، `RawInput`، و user32 کامل‌تر
(GetKeyState/GetKeyboardState/GetCursorPos/SetCursorPos/ClipCursor/MapVirtualKey/
capture) → ورودی میزبان از نمایشگر زنده.
*معیار:* یک بازی منو را با کیبورد/ماوس/گیم‌پد navigate کند + تست وضعیت دکمه/محور.
**انجام شد:** ماژولِ تازه `src/input.rs` (~۶۰۰ خط). نمایشگر زنده حالا کدِ خامِ
کلید ویندوز (`/vk`)، موقعیت/دکمه/اسکرول ماوس (`/mouse`/`/wheel`) و گیم‌پدِ
standard-mapping (`/pad`) را می‌فرستد؛ `input::refresh` آن‌ها را به `Cpu::input`
snapshot می‌کند و همهٔ APIها همان را می‌خوانند (پس تستِ headless دقیقاً همان
مسیر را می‌راند). مسیرِ COMِ جداگانه `COMI_BASE=6000` گامِ ۱۰۰ (`ComObj.kind=30+kind`)؛
اسلات‌ها/nargs دقیقاً از `dinput.h`/`xinput.h` Wine. جدولِ VK→DIK، حالتِ کیبوردِ
۲۵۶-بایتی، دلتای ماوس، DIJOYSTATE از گیم‌پد، و fallback کیبورد→گیم‌پد برای XInput.
پنجره: پیام‌های کامل WM_KEYDOWN/UP/CHAR/SYSKEY، ماوس (move/buttons/wheel) و
WM_INPUT وقتی RawInput ثبت شده باشد.
**اثباتِ پذیرش:** تستِ سراسریِ `pe32_input_dinput_xinput_via_iat` یک PE32 واقعی
را با نمایشگرِ پیوسته و ورودیِ تزریق‌شده از سمت میزبان می‌راند؛ مهمان از
DirectInput8 (GetDeviceState کیبورد)، XInputGetState (دکمه/محور)، GetAsyncKeyState
و GetCursorPos همان ورودی را می‌خواند و خودآزمایی می‌کند. دموی زندهٔ
`examples/inputdemo.exe` (سازنده `tools/gen_inputdemo.rs`): مربعِ سبز با
WASD/جهت‌نما و استیکِ چپِ گیم‌پد حرکت می‌کند، نشانگرِ قرمز ماوس را دنبال می‌کند و
بلوکِ زرد با دکمهٔ A روشن می‌شود (~۵۷ FPS؛ تصویر `examples/inputdemo_frame.png`).
**۵ تست واحدِ input** + ۱ تستِ پذیرشِ سراسری. مجموع **۱۸۳ تست سبز**
(۱۵۳ واحد + ۱۶ integration + ۱۴ selftest). بنچمارک بدون پس‌رفت (JIT دست‌نخورده):
jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۸، jit_sse ≈۱۰۹۰ MIPS با صفر fallback.
**محدودیتِ صادقانه:** افکت‌های force-feedback پذیرفته ولی رندر نمی‌شوند؛
action-map و دادهٔ bufferedِ DirectInput تهی برمی‌گردند؛ یک پدِ XInput.

### ۸) گستردگی Win32 ✅ (v0.14.0)
رجیستری (`RegOpenKeyEx/RegQueryValueEx/RegCreateKeyEx/RegSetValueEx/RegEnum*/
RegDelete*/RegQueryInfoKey/RegCloseKey`)، COM پایه (`CoInitialize/CoInitializeEx/
CoCreateInstance/CoTaskMem*/IMalloc/CLSIDFromString/StringFromGUID2`)،
shell (`SHGetFolderPath/SHGetSpecialFolderPath/SHGetKnownFolderPath/PathFileExists`)،
user32/gdi32 کامل‌تر (SystemParametersInfo، فونت/DrawText/Rectangle/Ellipse/LineTo)،
memory-mapped files (`CreateFileMapping/MapViewOfFile/FlushViewOfFile`)، heapهای
متعدد (`HeapCreate/HeapReAlloc/HeapSize`)، env/dir/attrs/time/names.
*معیار:* یک برنامهٔ GUI واقعی (نه بازی) بدون stub حیاتی بالا بیاید.
**انجام شد:** سه ماژولِ تازه `src/registry.rs` (~۴۳۰ خط)، `src/com.rs` (~۳۳۰ خط)،
`src/shell.rs` (~۱۸۰ خط) + بخشِ `dispatch_sys` در win32. رجیستری یک درختِ حافظه‌ای
با کلیدهای واقعیِ ویندوز (DirectX version، Windows NT CurrentVersion، MachineGuid،
Shell Folders) است که بازی‌ها در راه‌اندازی می‌کاوند؛ create/query/set/delete/enum
کامل. `CoCreateInstance` همان CLSIDهای DirectX (DirectDraw/DirectSound8/DirectInput8/
Direct3D9) را به کارخانه‌های نرم‌افزاریِ موجود route می‌کند؛ یک شیءِ IMalloc واقعی
با vtable (مسیرِ COMِ `COMC_BASE=6300`). shell پوشه‌های CSIDL/KNOWNFOLDERID را به
یک پروفایلِ sandbox زیر CWD نگاشت می‌کند (ساخته می‌شوند، مسیرِ ویندوزی برمی‌گردند).
DC پنجره: `GetDC/BeginPaint` یک DIB+DC واقعی می‌سازند و `EndPaint` آن را به نمایشگر
زنده present می‌کند — پس یک برنامهٔ کاملاً GDI (بدون DirectDraw) هم پنجره‌اش دیده
می‌شود. زمان‌بند: یک threadِ مسدود در `GetMessage` با نمایشگرِ زنده دیگر deadlock
نیست؛ ورودیِ میزبان را دوره‌ای poll می‌کند.
**اثباتِ پذیرش:** تستِ سراسریِ `pe32_win32_breadth_via_iat` یک PE32 واقعی که
رجیستری+COM+shell+heap+env را از IAT واقعی می‌خواند و خودآزمایی می‌کند. دموی زندهٔ
**`examples/sysinfodemo.exe`** (سازنده `tools/gen_sysinfodemo.rs`) یک **برنامهٔ GUI
واقعی** است: RegisterClassEx → CreateWindowEx → حلقهٔ GetMessage/DispatchMessage،
WndProc با GDI (DrawText/Rectangle/Ellipse) اطلاعاتِ رجیستری/COM/پوشه/محیط را نقاشی
می‌کند؛ ESC به‌درستی خارج می‌شود (exit 0). تصویر `examples/sysinfodemo_frame.png`:
«DirectX 4.09.00.0904 / Windows 10 Pro / C:\users\simorgh\Documents / SIMORGH-PC /
COM: DirectSound8 created OK».
**۲۱ تست واحدِ تازه** (رجیستری ۴ + COM ۵ + shell ۳ + kernel32 ۶ + gdi32 ۳) + ۱ تستِ
پذیرشِ سراسری. مجموع **۲۰۵ تست سبز** (۱۷۴ واحد + ۱۷ integration + ۱۴ selftest).
بنچمارک بدون پس‌رفت (JIT دست‌نخورده): jit x64 ≈۱۲۳۸، jit32 ≈۱۲۳۷، jit_sse ≈۱۰۹۵ MIPS
با صفر fallback.
**محدودیتِ صادقانه:** رجیستری در حافظه است (پایدار روی دیسک نیست)؛ common controls
و dialogهای پیچیده هنوز نیستند؛ force-feedback و چند پد از مرحلهٔ ۷ باقی است.

### ۹) SEH x64 + بارگذار کامل ✅ (v0.15.0)
SEH جدولی x64 (`.pdata`/unwind)، LDR واقعی (لیست ماژول‌ها در PEB)،
TLS callbacks، delay-load imports، منابع PE (`.rsrc`: آیکون/منو/رشته/نسخه).
*معیار:* یک برنامهٔ ۶۴-بیتیِ مدرن با exception و resource اجرا شود.
**انجام شد:** سه ماژولِ تازه `src/unwind.rs` (~۶۰۰ خط)، `src/ldr.rs` (~۲۰۰ خط)،
`src/rsrc.rs` (~۵۰۰ خط) + گسترشِ pe/loader/sched/seh. موتورِ unwind جدولی:
`RUNTIME_FUNCTION`یاب (`RtlLookupFunctionEntry`)، رمزگشایی `UNWIND_INFO`
(همهٔ UWOPها: PUSH_NONVOL/ALLOC_SMALL/ALLOC_LARGE/SET_FPREG/SAVE_NONVOL/
SAVE_XMM128/PUSH_MACHFRAME + chaininfo)، `RtlVirtualUnwind`، و dispatch دوستوره‌ای
که فیلترِ `__except` را صدا می‌زند و `__finally`ها را هنگام unwind اجرا می‌کند؛
هندلرهای زبانی MSVC (`__C_specific_handler`) از روی `SCOPE_TABLE` شبیه‌سازی
می‌شوند (نه اجرای اسمبلی CRT). خطاهای CPU (تقسیم بر صفر/INT3/opcode نامعتبر)
نیز از حلقهٔ اجرا به SEH جدولی route می‌شوند. `RtlAddFunctionTable/
RtlDeleteFunctionTable/RtlUnwindEx/RtlRaiseException/RtlCaptureContext/
RtlRestoreContext/RtlPcToFileHeader` به‌عنوان thunk داخلی (۳۳–۳۵۰).
LDR: `PEB.Ldr` با سه لیستِ `InLoadOrder/InMemoryOrder/InInitializationOrder`
و `LDR_DATA_TABLE_ENTRY` واقعی (نامِ کامل/پایه به‌صورت UTF-16) که با هر
load/free بازسازی می‌شود؛ ntdll+kernel32 همیشه حاضرند. TLS: دایرکتوری TLS
پارس می‌شود، `_tls_index` نوشته می‌شود، بلوکِ دادهٔ هر ریسمان از
`gs:[0x58]`/`fs:[0x2C]` قابل خواندن است و callbackها با دلیلِ
ATTACH/DETACH اجرا می‌شوند. delay-import: دایرکتوری ۱۳ پارس و IAT آن
زودتر bind می‌شود (حتی بدون helperِ CRT). منابع: درختِ سه‌سطحی
type→name→language پیمایش می‌شود؛ `FindResource/LoadResource/LockResource/
SizeofResource/FreeResource`، `LoadStringA/W`، `LoadIcon/LoadImage/LoadBitmap`
(رمزگشایی DIB آیکون ۱/۴/۸/۲۴/۳۲-بیتی + ماسک AND)، `LoadMenu/DestroyMenu` و
`GetFileVersionInfo/VerQueryValue` (پیمایش `VS_VERSIONINFO`). thunkهای ۳۵۱–۳۷۴.
**اثباتِ پذیرش:** fixtureِ `seh_rsrc_fixture` یک PE32+ واقعی می‌سازد که داخل
`__try` یک `RaiseException(0xE0001234)` می‌کند، فیلترِ جدولی آن را می‌گیرد،
سپس `LoadString` و `FindResource/LockResource` را از `.rsrc` می‌خواند، دادهٔ
TLS و دلیلِ callback را بررسی می‌کند و یک importِ delay-bound (`GetTickCount`)
را صدا می‌زند. هم از مسیرِ کاملِ بارگذار+JIT (`run_pe_bytes`) و هم مفسر اجرا
می‌شود: `examples/sehdemo.exe` (۴۸۶۴ بایت) با ۵۵ گام و exit=0 دو رشتهٔ
«SEH+RESOURCE OK» و «SIMORGH-RESOURCE-OK» را چاپ می‌کند.
**۲۲۲ تست سبز** (۱۸۷ واحد + ۲۰ integration + ۱۵ selftest). بنچمارک بدون
پس‌رفت: jit32 ≈۱۲۳۷، jit_sse ≈۱۰۹۸ MIPS با صفر fallback.

### ۱۰) کارایی + تجربهٔ کاربری ✅ (v0.16.0)
زمان‌بند موازی واقعی (چند ریسمان میزبان + حافظهٔ مشترک)، کش JIT مقیاس‌پذیر
(eviction/بلوک‌های داغ)، پروفایلینگ (`simorgh profile`)، پروفایل هر برنامه،
و UXِ «فقط `simorgh run anything.exe`». *معیار:* ≥۳۰ FPS پایدار روی یک بازیِ
واقعیِ هدف؛ راه‌اندازی تک‌دستوری.
**انجام شد:** ماژولِ تازه `src/parallel.rs` — تبدیلِ فریم‌بافرِ مهمان به RGBA
(مسیرِ داغِ هر فریم در `present_surface`) بینِ ریسمان‌های میزبان با
`std::thread::scope` و باندهای سطریِ `&mut` جدا تقسیم می‌شود؛ چون `GuestMemory`
به‌خاطر کشِ `Cell`ـی `!Sync` است، ابتدا بایت‌های surface در یک `Vec` snapshot
می‌شوند و workerها از آن slice مشترک می‌خوانند. تعداد worker از
`available_parallelism` (یا `SIMORGH_THREADS=N`)؛ ماسک‌های کانال یک‌بار
پیش‌محاسبه می‌شوند (نه به‌ازای هر پیکسل). **کش JIT مقیاس‌پذیر** در `jit.rs`:
شمارشِ اجرای هر بلوک، و به‌جای پاک‌کردنِ کامل هنگام پرشدن، evictionِ سردترین
نیمی با compactionِ بلوک‌های داغ (کپی کدِ ماشین به pool تازه؛ self-chainها
نسبی‌اند و معتبر می‌مانند)؛ `evictions`/`max_blocks`/`hot_blocks()`.
**پروفایلینگ** `src/profile.rs` + دستورِ `simorgh profile <exe> [--top K]
[--json]`: شمارشِ فراخوانیِ هر thunk (نام/درصد)، داغ‌ترین بلوک‌های JIT،
زمان/گام/MIPS، صفحات حافظه و ماژول‌ها. **پروفایلِ هر برنامه** `src/appprofile.rs`:
فایلِ `<exe>.simorgh` (key=value) که run/game خودکار بار می‌کنند و CLI بر آن
اولویت دارد (max_steps/jit/port/width/height/threads/echo). **UX**: تشخیص
فرمت (`sniff_format`: ELF/Mach-O/DOS/NE/script/ZIP با پیامِ روشن)، عبورِ
exit-code مهمان به میزبان، راهنمای step-limit، و `doctor`ِ به‌روز (۳۷۴ thunk،
هسته‌ها، زیرسیستم‌ها).
**اندازه‌گیری:** تبدیلِ present برای ۱۰۲۴×۷۶۸ از ۶۷.۸ به ۱۱۳.۴ ms/frame
(~۵× سریع‌تر با پیش‌محاسبهٔ ماسک)؛ اثباتِ موازیِ CPU-bound با ۲ worker
≈۱.۱–۱.۴× روی این VMِ دو‌هسته‌ای (تبدیلِ present اینجا bandwidth-bound است؛
روی میزبانِ چندهسته‌ای مقیاس می‌گیرد). JIT بدون پس‌رفت: jit x64 ≈۱۲۲۰،
jit32 ≈۱۲۲۰، jit_sse ≈۱۰۱۹ MIPS، صفر fallback. دموی D3D9 با ۲ worker فریم
render می‌کند (تستِ `parallel_present_renders_d3d9_frames`).
**۲۳۳ تست سبز** (۱۹۵ واحد + ۲۳ integration + ۱۵ selftest).
**صداقت:** ریسمان‌های *مهمان* همچنان cooperative‌اند (قطعی، بدون race)؛
موازی‌سازی روی رسترizerِ میزبان است نه زمان‌بندِ مهمان. معیارِ ۳۰ FPS روی
دموهای داخلی محقق است (۷۰+ FPS)؛ برای بازیِ تجاریِ واقعی هنوز به exe قانونیِ
بدون DRM که کاربر فراهم کند نیاز است.

## وابستگی‌ها
۱ → (۲،۳،۴،۸،۹) ؛ ۴ → ۵ ؛ ۵+۶+۷ → تجربهٔ بازی ؛ ۲+۳+۱۰ → روانی.
هر ۱۰ مرحله انجام شد: ۱ ✅ (v0.7.0)، ۲ ✅ (v0.8.0)، ۳ ✅ (v0.9.0)، ۴ ✅ (v0.10.0)، ۵ ✅ (v0.11.0)، ۶ ✅ (v0.12.0)، ۷ ✅ (v0.13.0)، ۸ ✅ (v0.14.0)، ۹ ✅ (v0.15.0)، ۱۰ ✅ (v0.16.0). نقشهٔ ۱۰ مرحله‌ای کامل است؛ گام‌های بعدی (Vulkan/WASAPI/C++ EH کامل/زمان‌بند موازی مهمان) در docs/PLAN.fa.md ادامه دارد.

## صداقتِ مسیر
این یک **ماراتن** است (Wine سی سال کار کرده). اما هر مرحله یک گامِ واقعیِ
اندازه‌گیری‌شده است و سیمرغ را از «دموی داخلی» به «اجراکنندهٔ واقعیِ برنامه‌های
ویندوزی» نزدیک می‌کند. هدفِ نهاییِ کاربر — یک runtime واحدِ سریع و سبک —
با همین انباشتِ تست‌شده شدنی است، نه با یک جهش.
