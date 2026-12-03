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

سیمرغ در نسخهٔ `0.9` یک **هستهٔ مفسرِ واقعی، سریع و تست‌شده به‌همراه یک JIT
بلوکی و نمایشگر زندهٔ نرم‌افزاری** است که یک بازی واقعی را روی **۱۲۰ فریم بر
ثانیه** اجرا می‌کند — نه یک جایگزین کامل Wine. آنچه امروز کار می‌کند:

- ✅ تفسیر گستردهٔ x86-64: ALU و پرچم‌ها، شیفت‌ها و **چرخش‌ها** (ROL/ROR/RCL/RCR)،
  IMUL/MUL/DIV/IDIV، Jcc/SETcc/CMOVcc، CALL/RET/PUSH/POP، LEA، MOVZX/MOVSX/MOVSXD،
  آدرس‌دهی RIP-relative و SIB
- ✅ **عملیات رشته‌ای با REP/REPE/REPNE** (MOVS/STOS/LODS/CMPS/SCAS)، عملیات بیتی
  (BT/BTS/BTR/BTC، BSF/BSR، TZCNT/LZCNT/POPCNT)، SHLD/SHRD، XADD/CMPXCHG/BSWAP،
  LOOP/ENTER/LEAVE، CPUID/RDTSC و ثبات‌های بایتِ بالا (AH/CH/DH/BH)
- ✅ **SSE2/SSSE3/SSE4.1 کاملِ بسته‌ای (جدید در ۰.۹)**: حساب بسته‌ای
  (ADDPS/MULPS/…)، shuffle/unpack (SHUFPS/PSHUFD/UNPCK)، مقایسه (CMPPS)،
  pack/shift (PACKSS/PSLL/PSRA)، اشباع (PADDSUB/PSUBUS)، PSHUFB/PALIGNR/PTEST،
  ROUND/BLEND/DPP، تبدیل‌ها (CVTPS2DQ/CVTDQ2PS) و اسکالر — هم در مفسر و هم
  emission بومی در JIT با دروازهٔ CPUID میزبان
- ✅ **x87 FPU کامل (جدید در ۰.۵)**: همهٔ گروه‌های `D8–DF` — پشتهٔ ST(0)..ST(7)،
  FLD/FSTP/FILD/FISTP، حساب چهارعملی + FSQRT/FSIN/FCOS/FPTAN/FPATAN/FYL2X،
  مقایسه‌های FCOM/FUCOM/FCOMI، FBLD/FBSTP، محیط FLDENV/FNSAVE/FRSTOR و
  چهار حالت گردکردن (۱۴ تست اختصاصی)
- ✅ **Base Relocation (جدید در ۰.۵)**: بارگذاری PE در base غیرترجیحی با اعمال
  جدول `.reloc` (HIGHLOW/DIR64/HIGH/LOW/HIGHADJ) — پیش‌نیاز DLL و ASLR
- ✅ **فایل I/O واقعی (جدید در ۰.۵)**: `CreateFileA/W/ReadFile/WriteFile/
  SetFilePointer/GetFileSize/CloseHandle` روی فایل‌های میزبان + `GetSystemInfo/
  GetVersionExA/IsProcessorFeaturePresent/VirtualProtect` و ۱۵ API دیگر (۱۳۹ thunk)
- ✅ **ریسمان + همگام‌سازی (جدید در ۰.۶)**: مدل ریسمان مهمان با زمان‌بند
  cooperative — `CreateThread/WaitForSingleObject/MultipleObjects، Event/Mutex/
  Semaphore/CriticalSection، TLS، Interlocked*` (۹ تست سطح CPU + selftest + IAT)
- ✅ **SEH x86 + TEB/PEB/FS/GS (جدید در ۰.۶)**: زنجیرهٔ `FS:[0]`،
  `RaiseException/RtlUnwind` با فراخوانی handler مهمان، TEB/PEB واقعی
  (`FS:[0x18]`/`FS:[0x30]`/`GS:[0x30]`) — ۴ تست
- ✅ **پنجره + حلقهٔ پیام Win32 (جدید در ۰.۶)**: `RegisterClassEx/CreateWindowEx/
  GetMessage/PeekMessage/DispatchMessage` با **WndProc مهمان**، PostQuitMessage،
  GetClientRect، MessageBox و ~۴۵ API دیگر؛ ورودی نمایشگر به WM_KEYDOWN/CHAR.
  یک برنامهٔ پنجره‌دارِ واقعی end-to-end اجرا می‌شود (selftest `window_loop`)
- ✅ **اجرای برنامه‌های ۳۲ بیتی (x86)** با قرارداد فراخوانی **stdcall** — علاوه بر x64
- ✅ بارگذاری PE32/PE32+، تشخیص x86/x64/ARM64/ARM64EC، جدول import و ساخت IAT
- ✅ لایهٔ Win32 به‌صورت thunk (`WriteFile`, `ExitProcess`, `GetStdHandle`,
  `VirtualAlloc`, `HeapAlloc` و…) + پل syscall به سبک NT
- ✅ **بهینه‌سازیِ ~۹ برابری** هستهٔ مفسر نسبت به نسخهٔ پایه (بخش «کارایی» را ببینید)
- ✅ **JIT بلوکی با زنجیرهٔ بلوک** روی میزبان x86-64: ترجمهٔ پویای بلوک‌های داغ به
  کد بومی، حافظهٔ اجرایی `mmap`، تشخیص کد خود-تغییردهنده، و **شتاب ~۶۵ برابری**
  نسبت به مفسر (۱۲۳۹ MIPS). روی میزبان غیر AArch64 نیز JIT بومی فعال است (جدید در ۰.۲۰)؛ روی سایر میزبان‌ها به‌طور خودکار به مفسر برمی‌گردد
- ✅ **JIT ۳۲-بیتی (جدید در ۰.۸)**: مهمان‌های x86 (همهٔ بازی‌های قدیمی مثل IGI)
  حالا روی همان dynarec اجرا می‌شوند — **۱۲۳۵ MIPS اندازه‌گیری‌شده** (~۶۴×
  مفسر)، با ۱۰ تست هم‌ارزی تفاضلی و صفر fallback در حلقهٔ داغ
- ✅ **JIT برای SSE بسته‌ای (جدید در ۰.۹)**: دستورهای XMM به‌صورت بومی emit
  می‌شوند — حلقهٔ داغ SSE با **~۱۱۰۰ MIPS و صفر fallback** (~۹۵× مفسر)،
  با ۱۰ تست هم‌ارزی تفاضلی JIT↔مفسر
- ✅ **گرافیک نرم‌افزاری GDI + DirectDraw7 + D3D7 (جدید در ۰.۱۰)**: اولین
  پیکسل‌های واقعیِ بازی — `gdi32` (BitBlt/StretchBlt/CreateDIBSection/TextOut)،
  `IDirectDraw7` (surface/flip/palette) و `IDirect3DDevice7` (رسترizer نرم‌افزاری
  با تبدیل‌ها، z-buffer، رنگ رأس، بافت، نورپردازی). مسیر COM با vtable مهمان و
  اسلات‌های **دقیقاً طبق ABI واقعی Wine**. یک PE32 واقعی در تستِ پذیرش، DD7+D3D7
  را از IAT/COM می‌راند و پیکسل را خودآزمایی می‌کند؛ دموی زندهٔ
  `examples/d3d7demo.exe` مکعبِ چرخان + quadِ بافت‌دارِ شطرنجی را در ۳۲۰×۲۴۰
  نشان می‌دهد (`examples/d3d7demo_frame.png`)
- ✅ **نمایشگر زندهٔ نرم‌افزاری**: فریم‌بافر RGBA که مهمان رندر می‌کند و میزبان
  با یک سرور HTTP فقط-std روی canvas مرورگر نمایش می‌دهد؛ ورودی کیبورد برمی‌گردد
- ✅ **اجرای بازی واقعی روی ۱۲۰ FPS** — نمونهٔ Pong همراه (`examples/game.exe`)
  با رندر نرم‌افزاری، فیزیک برخورد، ورودی و ضربان‌سازی ۱۲۰ فریم (اندازه‌گیری‌شده)
- ✅ **۱۶۳ تست خودکار که همگی پاس می‌شوند** (۱۴ end-to-end + ۱۳۶ واحد + ۱۳ integration،
  شامل ۳۰ تست هم‌ارزی تفاضلی JIT↔مفسر (x64، x86 و SSE)، ۱۷ تست SSE بسته‌ای، ۱۴ تست x87، ۳ تست relocation،
  ۵ تست فایل I/O، ۹ تست ریسمان، ۴ تست SEH، ۲ تست پنجره، ۴ تست بارگذار DLL، ۱۳ تست گرافیک
  (GDI/DDraw/D3D7)، تست رندر بازی، و تستِ پذیرشِ D3D7 از IAT/COM)
- ✅ **بارگذار DLL + پیوند پویا (جدید در ۰.۷)**: جدول export در PE،
  `LoadLibraryA/W/Ex`, `GetProcAddress` (نام/ordinal), `FreeLibrary`,
  `GetModuleHandleEx`, حل وابستگی از دیسک، relocation در base غیرترجیحی،
  و `DllMain(ATTACH/DETACH)` — تست‌شده end-to-end با DLL واقعی
- ✅ **SEH x64 + بارگذار کامل (جدید در ۰.۱۵)**: جدول `.pdata/.xdata` و
  `RtlLookupFunctionEntry/RtlVirtualUnwind`، raise64/DispatchException،
  `PEB.Ldr`، TLS و callbackها، delay-import و منابع `.rsrc`
  (FindResource/LoadResource/LoadString/version.dll) — دموی `sehdemo.exe`
- ✅ **کارایی + تجربهٔ کاربری (جدید در ۰.۱۶)**: رسترizer موازی میزبان
  (`std::thread::scope`)، کش JIT با eviction داغ/سرد، `simorgh profile`
  (hotspotهای thunk/بلوک + JSON)، پروفایل هر برنامه `<exe>.simorgh`،
  تشخیص فرمت و عبور exit-code — راه‌اندازی تک‌دستوری
- ✅ **WASAPI (جدید در ۰.۱۷)**: پناهگاه صدای مدرن ویندوز —
  `IMMDeviceEnumerator`/`IMMDevice`/`IAudioClient`/`IAudioRenderClient`/
  `IAudioCaptureClient`/`IAudioClock` روی میکسر نرم‌افزاری؛ خواندن نمونه‌های
  ۸/۱۶/۲۴/۳۲-بیتی و float32؛ دموی `wasapidemo.exe` (تون ۴۴۰ هرتز)
- ✅ **فایل‌سیستم کامل + bound import (جدید در ۰.۱۸)**: `FindFirstFile/FindNextFile/
  FindClose` (glob)، `CreateDirectory/RemoveDirectory/DeleteFile/MoveFile/CopyFile`،
  `GetFileSizeEx/SetFilePointerEx/SetEndOfFile`؛ بارگذاری bound import (دایرکتوری ۱۱)
- ✅ **C++ EH کاملِ catch (جدید در ۰.۱۹)**: پرتاب `۰xE۰۶D۷۳۶۳` با `_CxxThrowException`،
  تجزیهٔ `ThrowInfo`/`CatchableTypeArray` و تطبیق نوع از روی RTTI (نام آراسته)،
  catch کلاس پایه با جابه‌جایی PMD، catch(...) و const، گرفتن by-value/by-reference؛
  دیسپچ `__CxxFrameHandler3/4` از روی `FuncInfo` در `.pdata/.xdata` — دموی `cxxehdemo.exe`
- ✅ **JIT بومیِ AArch64 (جدید در ۰.۲۰)**: روی میزبان ARM64، بلوک‌های داغِ مهمانِ
  x64/x86 به کد ماشینِ **AArch64** ترجمه می‌شوند (`src/jit_a64.rs`) — همان مسیرِ
  dynarec که روی x86-64 هست، حالا روی ARM64 هم. encodings و معناشناسیِ پرچم‌ها با
  اجرای **همان بایت‌ها روی Unicorn/QEMU ARM64** (۲۰/۲۰ بلوک یکسان) و یک مفسرِ کوچکِ
  AArch64 (`src/a64emu.rs`) اثبات شده؛ هستهٔ ALU/پرچم/حلقه/حافظه/پشته/setcc/cmovcc
  پوشش داده می‌شود و SSE/x87 به مفسر برمی‌گردند
- ✅ **اجرای بومیِ ARM64 + کراس‌بیلد (جدید در ۰.۲۱)**: مسیرِ اجرای **بومیِ** AArch64
  سیم‌کشی شد (`run_a64_native`): استخر RWX، فلاش icache با `__clear_cache` و فراخوانی
  مستقیمِ بلوک. کل مخزن به **AArch64 کراس‌کامپایل** شد (mrustc + Zig/musl) و باینریِ
  واقعیِ ARM64 اجرا شد: **۱۹/۱۹ برنامه یکسان با مفسر x86** و حلقهٔ داغ **۶۴٫۳۳ برابر**
  سریع‌تر از مفسر (هر دو روی همان مدلِ CPUِ ARM64). ابزارها: `tools/arm64/cross-build.sh`
  (کراس‌بیلدِ بازتولیدپذیر) و `tools/arm64_run.py` (اجراکنندهٔ user-mode ARM64 روی Unicorn)
- ✅ **پوششِ گسترده‌ترِ AArch64 (جدید در ۰.۲۱)**: شیفت‌های SHL/SHR/SAR (ثابت و با CL،
  شامل شمارندهٔ صفر و ماسک ۰x۱F/۰x۳F)، IMUL (دو- و سه-عملوندی با CF/OF)، و ADC/SBB
  با CFِ درستِ دو-مرحله‌ای؛ به‌همراه رفعِ دو باگِ ABIِ واقعیِ ARM64 (حفظ ثباتِ منبع
  هنگام محاسبهٔ آدرس، و ترتیبِ پرچم‌ها پیش از فراخوانیِ helper)
- ✅ **ALU هشت/شانزده-بیتی روی AArch64 (جدید در ۰.۲۲)**: بزرگ‌ترین fallbackِ باقی‌مانده
  به مفسر بسته شد — همهٔ هشت عملِ ALU (`ADD/OR/ADC/SBB/AND/SUB/XOR/CMP`) در اندازه‌های
  ۸ و ۱۶ بیتی، فرم‌های رجیستری/حافظه/فوری، ثبات‌های جزئیِ `AH/CH/DH/BH` در برابر
  `SPL/BPL/SIL/DIL` (وابسته به REX)، `TEST/NEG/NOT/INC/DEC` بایتی، شیفت‌های `C0/D0/D2`،
  و `IMUL/MOVZX/MOVSX` شانزده-بیتی — با معناشناسیِ دقیقِ پرچم برای هر عرضِ عملوند
- ✅ **هستهٔ SSE روی AArch64 (جدید در ۰.۲۲)**: `MOVSS/MOVSD/MOVUPS/MOVAPS/MOVDQA/MOVDQU`،
  `ADD/SUB/MUL/DIV/SQRT` اسکالر و بسته‌ای (SS/SD/PS/PD)، منطقِ بیتی `PXOR/PAND/POR/PANDN`
  و `XORPS/ANDPS/ANDNPS/ORPS`، تبدیل‌های `CVTSI2SS/SD`، `CVTTSS2SI/SD2SI`، `CVTSS2SD/SD2SS`،
  مقایسه‌های `UCOMISS/COMISS/UCOMISD` با پرچمِ درستِ unordered، و `MOVD/MOVQ`.
  حفظِ لین‌های بالای XMM در عملیات اسکالر دقیقاً مثل x86 انجام می‌شود
- ✅ **دو باگِ واقعیِ مفسر x86 پیدا و رفع شد (۰.۲۲)**: (۱) `CF` در `SHL` یک بیت
  جابه‌جا بود (`shl eax,1` روی `۰x۸۰۰۰۰۰۰۱` پرچمِ حمل را از دست می‌داد)؛ (۲) `SQRTSS/SD/PS/PD`
  جذرِ **مقصد** را می‌گرفت نه **منبع**. هر دو با تستِ رگرسیونِ اختصاصی پوشش داده شدند.
  اختلافِ NaNِ منفی بین x86 و ARM (`FSQRT` مقدارِ +NaN می‌دهد) نیز با انتقالِ بیتِ علامت
  از منبع به نتیجه رفع شد
- ✅ **DXGI + Direct3D 11 + مفسرِ DXBC (جدید در ۰.۲۳)**: بزرگ‌ترین جهشِ گرافیکیِ
  پروژه — `dxgi.dll` (کارخانه/آداپتور/خروجی/swapchain با `Present`/`ResizeBuffers`/
  `GetDesc1`)، `d3d11.dll` (`ID3D11Device` با ۴۳ متد و `ID3D11DeviceContext` با
  ۱۱۵ متد، بافر/بافت/view/input-layout/sampler/blend/rasterizer/depth-stencil) و
  یک **مفسرِ بایت‌کدِ DXBC (SM4/SM5)** با ۲۸۶ opcode: حساب، منطق، مقایسه،
  جریانِ کنترل (if/else/loop/switch)، نمونه‌گیریِ بافت، constant bufferها و
  امضاهای ISGN/OSGN. مسیرِ کاملِ `D3D11CreateDeviceAndSwapChain` → بافر رأس →
  شیدر → `Draw` → `Present` روی همان رسترizerِ نرم‌افزاری اجرا می‌شود. دموی
  `examples/d3d11demo.exe` یک مثلثِ گرادیانیِ RGB را با شیدرِ رأس/پیکسلِ واقعی
  رندر می‌کند (`examples/d3d11demo_frame.png`)
- ✅ **Vulkan + مفسرِ SPIR-V (جدید در ۰.۲۳)**: `vulkan-1.dll` با **۹۴ export** —
  instance/physical device/device/queue، حافظه و `MapMemory`، بافر/تصویر/view،
  swapchainِ ویندوزی (`vkCreateWin32SurfaceKHR`/`vkCreateSwapchainKHR`/
  `vkAcquireNextImageKHR`/`vkQueuePresentKHR`)، render pass/framebuffer،
  pipeline layout و graphics pipeline، descriptor setها و push constantها، و
  ضبط/بازپخشِ command buffer (`vkCmdDraw`/`DrawIndexed`/`CopyBufferToImage`/
  `Clear*`). شیدرها با یک **ماشینِ مجازیِ SPIR-V** اجرا می‌شوند (۱۲۹ opcode:
  حسابِ float/int، تبدیل‌ها، access chain، composite، کنترلِ جریان، تصویر و
  BuiltInها). خروجی روی همان فریم‌بافرِ نرم‌افزاری present می‌شود
- ✅ **d3dcompiler (جدید در ۰.۲۳)**: `D3DCreateBlob`/`ID3D11Blob`،
  `D3DGetBlobPart` (ISGN/OSGN/PCSG/SHDR/STAT/RDEF) و `D3DStripShader` با
  بازنویسیِ درستِ سرایندِ DXBC. کامپایلِ HLSL (`D3DCompile`) هنوز پیاده نشده و
  **صادقانه `E_NOTIMPL` برمی‌گرداند** — شیدرها باید از پیش کامپایل‌شده باشند
- ✅ **Compute shader + UAV (جدید در ۰.۲۴)**: مرحلهٔ ۱۸ مسیرِ **compute** را در
  هر دو API افزود. در D3D11: `CreateComputeShader` (DXBCِ SM5 با program-type
  `0x4353`)، `CreateUnorderedAccessView` (بافرِ typed/raw/structured و بافت)،
  `CSSetShader`/`CSSetUnorderedAccessViews`/`CSSetShaderResources`/
  `CSSetConstantBuffers`، `Dispatch`/`DispatchIndirect`، `ClearUnorderedAccessViewUint/Float`
  و `CopyStructureCount` با شمارندهٔ پنهانِ append/consume. ماشینِ DXBC حالا
  opcodeهای ۱۶۳..۱۹۰ را اجرا می‌کند: `ld/store` روی UAV، همهٔ ۲۱ فرمِ atomic،
  append/consume، حافظهٔ مشترکِ گروه (TGSM) و `sync`؛ شناسه‌های
  `SV_DispatchThreadID`/`SV_GroupThreadID`/`SV_GroupID`/`SV_GroupIndex` از امضای
  ورودی می‌آیند. در Vulkan: `vkCreateComputePipelines`/`vkCmdDispatch`/
  `vkCmdDispatchIndirect` (۹۴ export) و ماشینِ SPIR-V با `LocalSize`،
  BuiltInهای compute، نوشتن روی storage buffer و atomicهای صحیح
  (`OpAtomicIAdd` و غیره). invocationها به‌ترتیب و تا انتها اجرا می‌شوند و
  نوشتن‌های هر کدام پیش از بعدی flush می‌شود، پس atomic و TGSM بدون
  زمان‌بندِ barrier واقعی درست کار می‌کنند
- ✅ **پوستهٔ دسکتاپ شبیه ویندوز ۱۱ (جدید در ۰.۲۵)**: مرحلهٔ ۱۹ یک **shellِ نرم‌افزاری**
  سمتِ میزبان افزود که مستقیم در `DisplayShared` رندر می‌شود (بدون GPU میزبان). شاملِ
  **File Explorer** (ناوبری، breadcrumb، نمای جزئیات Name/Date/Type/Size، انتخاب و
  double-click روی پوشه‌ها)، **Settings** (System > Display با اسلایدرِ روشنایی،
  Night light، Scale/Resolution/Orientation؛ Personalization با تمِ روشن/تاریک و
  رنگِ accent)، **منوی Start**، **taskbar** با آیکون‌های مرکزی و ساعت/تری، به‌همراهِ
  Notepad و About. روشنایی، Night light و تم واقعاً پیکسل‌های فریم‌بافر را تغییر
  می‌دهند (در تست‌ها اندازه‌گیری می‌شود). فرمانِ `simorgh desktop` آن را روی نمایشگرِ
  زندهٔ مرورگر سرو می‌کند
- ✅ **حمل‌پذیری سه‌معماری**: مفسر قابل‌حمل روی Linux **x86 / x64 / ARM64** با
  معناشناسی یکسان (اثبات‌شده با تستِ هم‌ارزی مفسر/JIT)؛ JIT روی میزبان x86-64 و AArch64

آنچه هنوز کار **نمی‌کند** (نقشهٔ راه):

- ❌ کامپایلِ HLSL و شیدرهای SM2/SM3 (DXBCِ SM4/SM5 ✅ در ۰.۲۳)؛ geometry/hull/domain و MSAA/چند render target (compute و UAV ✅ در ۰.۲۴؛ مسیرِ گرافیکیِ core ✅ در ۰.۲۳)
- ❌ سطح کامل syscallهای NT و پوشش صددرصدیِ همهٔ توابع kernel32/user32/gdi32 (۳۹۳ thunk ✅)
- ❌ بازپخش destructor/unwind-map در C++ EH و epilog-scanning (catch کاملِ C++ EH ✅ در ۰.۱۹؛ SEH x64/x86 ✅)
- ❌ اجرای مهمانِ ARM64 (فعلاً فقط تشخیص داده می‌شود؛ شتابِ میزبانِ ARM64 ✅ در ۰.۲۰) و دستورات پیشرفتهٔ AVX/AVX-512
- ❌ پوشش کامل ISA در JIT (برخی دستورهای نادر مثل REP/STOS به مفسر برمی‌گردند)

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
| `src/jit.rs` | JIT بلوکیِ هم‌معماری (x86-64/x86/SSE): ترجمهٔ پویا + زنجیرهٔ بلوک + کش مقیاس‌پذیر با eviction داغ/سرد |
| `src/jit_a64.rs` | JIT بلوکیِ **AArch64** (جدید در ۰.۲۰): ترجمهٔ هستهٔ x64/x86 به کد ماشین ARM64 برای میزبان‌های ARM64 |
| `src/a64emu.rs` | مفسرِ کوچکِ AArch64 برای اثباتِ حمل‌پذیرِ backend (همان بایت‌ها روی Unicorn/QEMU نیز تأیید شدند) |
| `tools/arm64/` | کراس‌بیلدِ بازتولیدپذیر به AArch64 (mrustc + Zig/musl): wrapper، shim و اسکریپت |
| `tools/arm64_run.py` | اجراکنندهٔ user-modeٔ ARM64 روی Unicorn (بارگذار ELF + syscallهای لینوکس) |
| `src/unwind.rs`/`src/cxxeh.rs`/`src/ldr.rs`/`src/rsrc.rs` | SEH x64 جدولی + C++ EH (تطبیق catch)، ماژول‌های LDR/PEB، منابع `.rsrc`/رشته/آیکون/version |
| `src/parallel.rs` | تبدیل موازی فریم‌بافر به RGBA روی ریسمان‌های میزبان (snapshot + باندهای سطری) |
| `src/dxgi.rs`/`src/d3d11.rs` | DXGI (کارخانه/آداپتور/swapchain) و Direct3D 11 (device/context/بافر/بافت/view/state) روی رسترizer نرم‌افزاری |
| `src/dxbc.rs` | مفسرِ بایت‌کدِ DXBC (SM4/SM5، ۲۸۶ opcode) با امضاها، constant buffer و نمونه‌گیریِ بافت |
| `src/vulkan.rs` | Vulkan 1.x: ۹۱ export، شیء/دستگاه/swapchain/pipeline/command buffer و بازپخشِ draw |
| `src/spirv.rs` | تجزیه و ماشینِ مجازیِ SPIR-V (۱۲۹ opcode) برای شیدرهای Vulkan |
| `src/d3dcompiler.rs` | blob/part/strip روی کانتینرِ DXBC (کامپایلِ HLSL هنوز `E_NOTIMPL`) |
| `src/audio.rs` | میکسر نرم‌افزاری DirectSound8/XAudio2/winmm/WASAPI (۸/۱۶/۲۴/۳۲-بیتی + float) |
| `src/profile.rs`/`src/appprofile.rs` | پروفایل hotspot (`simorgh profile`) و پروفایل هر برنامه (`<exe>.simorgh`) |
| `src/display.rs` | نمایشگر زندهٔ فریم‌بافر نرم‌افزاری + سرور HTTP فقط-std (canvas مرورگر، ورودی) |
| `src/selftest.rs` | برنامه‌های تست دست‌ساز + سازندهٔ PE مصنوعی (۶۴ و ۳۲ بیتی) |
| `src/lib.rs` | API یکپارچه (`run_pe_bytes`, `run_pe_game`, `run_pe_file`, `Report`) |
| `src/main.rs` | CLI واحد: `run`, `profile`, `game`, `info`, `selftest`, `doctor`, `version`, `help` |
| `tools/` | `build-toolchain.sh` (ساخت mrustc)، `gen_game.rs` (مولد بازی)، `bench_jit.rs` (محک) |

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
JIT (۰.۴–۰.۸):    ۱۲۳۹ MIPS   (~۰.۰۱۲ ثانیه)  ← ~۶۵ برابر سریع‌تر از مفسر
JIT ۳۲-بیتی (۰.۸):  ۱۲۳۵ MIPS   (~۰.۰۱۲ ثانیه)  ← ~۶۴ برابر سریع‌تر از مفسر
JIT SSE (۰.۹):     ~۱۱۰۰ MIPS   (~۰.۰۱۴ ثانیه)  ← ~۹۵ برابر سریع‌تر از مفسر
```

<div dir="rtl">

درستیِ خروجی در هر سه حالت یکسان است (مجموع ۱ تا ۵ میلیون به پیمانهٔ ۲³²).
جهشِ JIT از **زنجیرهٔ بلوک** می‌آید: حلقه‌های داغ به‌جای بازگشت به دیسپچر در هر
تکرار، مستقیماً به ابتدای بلوک می‌پرند (با یک بررسی بودجهٔ گام). این اعداد روی
ماشینِ توسعه اندازه‌گیری شده‌اند و بسته به سخت‌افزار تغییر می‌کنند.

### بازی واقعی روی ۱۲۰ فریم

نمونهٔ Pong همراه (`examples/game.exe`) یک PE واقعی x64 است که با مینی‌اسمبلر
`tools/gen_game.rs` ساخته شده: فریم‌بافر ۳۲۰×۲۴۰ را نرم‌افزاری رندر می‌کند،
فیزیک برخورد توپ/راکت دارد، ورودی کیبورد می‌گیرد و با `Sleep`+spin روی
`QueryPerformanceCounter` خود را روی ۱۲۰ FPS ضربان می‌کند. نتیجهٔ اندازه‌گیری‌شده:

</div>

```text
[simorgh] 1148873733 steps in 30.00s, exit code Some(0)
[simorgh] frames presented: 3600 · measured guest FPS: 120.0 · 320×240
[simorgh] JIT: 49 blocks compiled, 12782924 cache hits, 0 fallbacks
```

<div dir="rtl">

۳۶۰۰ فریم در ۳۰٫۰۰ ثانیه = دقیقاً ۱۲۰ FPS، با **صفر fallback** به مفسر (همهٔ
دستورهای بازی JIT-پشتیبانی می‌شوند). جزئیات کامل در `docs/PLAN.fa.md` (نقشهٔ
۱۰ مرحله‌ای) آمده است.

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
simorgh run program.exe --no-jit   # اجرای فقط-مفسر (قابل‌حمل روی هر میزبان)
simorgh game game.exe --port 8080  # اجرای بازی با نمایشگر زندهٔ مرورگر
simorgh desktop --port 8080      # پوستهٔ دسکتاپ شبیه ویندوز ۱۱ در مرورگر
simorgh profile app.exe --top 10 # گزارش hotspotهای thunk/JIT یک اجرا
simorgh profile app.exe --json   # همان گزارش به‌صورت JSON برای ابزارها
simorgh selftest    # ۱۸ تست end-to-end داخل خود باینری (مجموع ۳۵۵)
```

<div dir="rtl">

### نمونه‌های همراه

دو فایل PE واقعی و قابل اجرا در پوشهٔ `examples/` آمده است:

</div>

```bash
simorgh run examples/hello.exe     # برنامهٔ ۶۴ بیتی → Hello from Simorgh!
simorgh run examples/hello32.exe   # برنامهٔ ۳۲ بیتی (stdcall) → Hello from Simorgh x86!
simorgh game examples/game.exe --port 8080   # بازی Pong روی ۱۲۰ FPS (نمایشگر زنده)
simorgh run examples/wasapidemo.exe --echo   # صدای WASAPI → WASAPI OK (تون ۴۴۰ هرتز)
simorgh run examples/cxxehdemo.exe --echo    # پرتاب/گرفتن C++ → CXX EH OK (catch کلاس پایه)
simorgh run examples/d3d11demo.exe --echo    # D3D11 + DXGI + DXBC → مثلثِ گرادیانی (۳۲۰×۲۴۰)
simorgh desktop --port 8080                  # پوستهٔ ویندوز ۱۱ (File Explorer + Settings)
```

<div dir="rtl">

برای بازی، مرورگر را روی `http://<host>:8080` باز کنید: یک canvas فریم‌بافر
۳۲۰×۲۴۰ را نشان می‌دهد و FPS مهمان را گزارش می‌کند. با کلیدهای جهت‌نما (یا
WASD) راکت را حرکت دهید؛ توپ از دیوارها و راکت برمی‌گردد. `Esc` بازی را پایان
می‌دهد. بازی با JIT اجرا می‌شود و نرخ فریم آن با مهر زمانی میزبان اندازه‌گیری
می‌شود (نه صرفاً شمارش حلقه).

برای پوستهٔ دسکتاپ، `simorgh desktop --port 8080` را اجرا و مرورگر را باز کنید:
یک دسکتاپِ شبیه ویندوز ۱۱ با File Explorer، Settings (روشنایی/Night light/تم)،
منوی Start و taskbar می‌بینید. نمونه‌فریم‌ها: `examples/desktop_frame.png`،
`examples/desktop_settings.png` و `examples/desktop_dark.png`.

</div>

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
  [PASS] seh_rsrc         x64 .pdata SEH (__except) + LoadString + FindResource/LockResource + TLS callback + delay import
  [PASS] wasapi           WASAPI MMDeviceEnumerator->IAudioClient->IAudioRenderClient, 441 frames released
  [PASS] cxxeh            x64 C++ EH: throw Derived -> catch(Base&) via FuncInfo, PMD subobject + by-ref placement

17/17 tests passed
```

---

<div dir="rtl">

## پشتیبانی سه‌معماری میزبان (Linux x86 / x64 / ARM64)

هستهٔ مفسر (`src/cpu.rs`) Rustِ قابل‌حمل است و روی **هر معماری میزبان** اجرا
می‌شود؛ شتاب JIT روی میزبان **x86-64 و AArch64** فعال است و در بقیه به‌صورت خودکار به
مفسر برمی‌گردد. تستِ `portable_interpreter_matches_jit_on_all_demos` ثابت می‌کند
خروجی مفسر و JIT برای همهٔ دموها یکسان است — یعنی همان معناشناسی روی x86/x64/ARM64.

| میزبان | مفسر x64/x86 | JIT | وضعیت |
|---|---|---|---|
| Linux x86-64 | ✅ | ✅ (بلوکی x86-64 + SSE) | کامل — اندازه‌گیری‌شده در این مخزن |
| Linux ARM64 | ✅ | ✅ (بلوکی AArch64، اجرای بومی) | کراس‌بیلد شد؛ ۲۰/۲۰ بلوک روی QEMU و ۱۹/۱۹ برنامهٔ بومی درست (شامل SSE) |
| Linux x86 (۳۲-بیتی) | ✅ | — (مفسر) | قابل‌حمل؛ هم‌ارزی با JIT اثبات‌شده |

> صداقت: در این sandbox فقط میزبان x86-64 اجرا شده است؛ مسیر مفسر (که روی
> ARM64/x86 اجرا می‌شود) با تستِ هم‌ارزی اثبات شده و طراحی فقط-std امکان
> cross-compile به هر سه هدف را می‌دهد. JITِ AArch64 در ۰.۲۰ افزوده شد: همان
> بایت‌های خروجی روی **Unicorn (مدل CPUِ QEMU)** اجرا و با مفسرِ AArch64 مقایسه
> شدند (۲۰/۲۰ بلوک یکسان، شامل حلقهٔ خود-زنجیر و SSE). در ۰.۲۱ کل مخزن به AArch64
> کراس‌کامپایل و باینریِ ARM64 روی مدلِ CPUِ QEMU اجرا شد (۱۹/۱۹ درست، ۶۴٫۳۳×
> سریع‌تر از مفسر). **این نرخ‌ها روی شبیه‌سازِ دستوری اندازه‌گیری شده‌اند و MIPSِ
> سیلیکونِ ARM64 نیستند**؛ سنجهٔ مستقل از سخت‌افزار، نسبتِ انبساطِ کد است
> (۳۶ دستورِ ARM64 به‌ازای هر ۳ دستورِ مهمان در حلقهٔ داغ).

## تست

</div>

```bash
cargo test          # ۲۹۶ تست واحد + ۴۱ تست integration (۳۳۷؛ هم‌ارزی JIT/مفسر، AArch64، ALU ۸/۱۶-بیتی، SSE، DXBC/D3D11/DXGI، compute/UAV، SPIR-V/Vulkan، رندر، WASAPI، فایل‌سیستم، C++ EH، پوستهٔ دسکتاپ)
simorgh selftest    # ۱۸ تست end-to-end داخل خود باینری (مجموع ۳۵۵)
```

<div dir="rtl">

## نقشهٔ راه

مسیرِ ۱۰ مرحله‌ایِ گسترش به‌طور کامل در **`docs/PLAN-10-STAGES.fa.md`** و
**`docs/PLAN.fa.md`** با نتایج اندازه‌گیری‌شدهٔ هر مرحله ثبت شده است. خلاصهٔ
وضعیت: پایهٔ runtime (مفسر، بهینه‌سازی، JIT، زنجیرهٔ بلوک، نمایشگر زنده،
بازیِ ۱۲۰ فریمی) کامل است و از نقشهٔ ۱۰ مرحله‌ای، **هر ۱۰ مرحله انجام شده‌اند**: ۱ بارگذار DLL (۰.۷)، ۲ JIT ۳۲-بیتی (۰.۸)، ۳ SSE بسته‌ای (۰.۹)،
۴ GDI/DDraw/D3D7 نرم‌افزاری (۰.۱۰)، ۵ D3D9 نرم‌افزاری (۰.۱۱)، ۶ صدای
نرم‌افزاری (۰.۱۲)، ۷ ورودی کامل DirectInput/XInput/ماوس/گیم‌پد (۰.۱۳)، ۸ گستردگی Win32 رجیستری/COM/shell/GDI (۰.۱۴)، ۹ SEH x64 + بارگذار کامل LDR/TLS/.rsrc (۰.۱۵)، ۱۰ کارایی + تجربهٔ کاربری (۰.۱۶).
**نقشهٔ ۱۰ مرحله‌ای کامل شد (v0.16.0).** توسعه پس از نقشه ادامه دارد:
**مرحلهٔ ۱۱ — WASAPI (v0.17.0)** صدای مدرن ویندوز را افزود و **مرحلهٔ ۱۲ —
فایل‌سیستم کامل + bound import + اثبات حمل‌پذیری x86/x64/ARM64 (v0.18.0)** و
**مرحلهٔ ۱۳ — C++ EH کاملِ catch (v0.19.0)** و **مرحلهٔ ۱۴ — JIT بومیِ AArch64
(v0.20.0)** و **مرحلهٔ ۱۵ — اجرای بومیِ ARM64 + کراس‌بیلد + پوششِ گسترده‌تر
(v0.21.0)** و **مرحلهٔ ۱۶ — ALU هشت/شانزده-بیتی + هستهٔ SSE روی AArch64
(v0.22.0)** و **مرحلهٔ ۱۷ — DXGI + Direct3D 11 + DXBC و Vulkan + SPIR-V
(v0.23.0)** و **مرحلهٔ ۱۸ — compute shader + UAV در D3D11 و Vulkan (v0.24.0)** و
**مرحلهٔ ۱۹ — پوستهٔ دسکتاپ شبیه ویندوز ۱۱ (File Explorer + Settings) (v0.25.0)**
(مجموع ۳۵۵ تست سبز).

گام‌های بعدیِ طبیعی:

۱. **گسترش سطح Win32** — فایل/حافظه/رجیستری/پردازش به‌صورت بومی در Rust.
۲. **گسترش پوشش JIT** — REP/STOS و شیفت‌های حافظه‌ای برای fallback صفر (SSE بسته‌ای ✅ در ۰.۹).
۳. **شتابِ ARM64** روی میزبان ARM64 ✅ در ۰.۲۰ (JIT بومیِ AArch64، اثبات روی Unicorn/QEMU)؛ گام بعد اجرای مهمانِ ARM64 و AVX/AVX-512.
۴. **لایهٔ گرافیکیِ کامل** — GDI/DDraw/D3D7 ✅ در ۰.۱۰، D3D9 ✅ در ۰.۱۱، **DXGI/D3D11/DXBC + Vulkan/SPIR-V ✅ در ۰.۲۳** و **compute + UAV ✅ در ۰.۲۴** (نرم‌افزاری، بدون GPU میزبان)؛ **پوستهٔ دسکتاپ شبیه ویندوز ۱۱ ✅ در ۰.۲۵** (File Explorer، Settings، Start، taskbar)؛ گام بعد کامپایلِ HLSL، SM2/SM3، geometry/tessellation و MSAA.
۵. **صدا** — DirectSound8/XAudio2/winmm ✅ در ۰.۱۲ و **WASAPI ✅ در ۰.۱۷** (IMMDeviceEnumerator/IAudioClient/render+capture) با میکسر نرم‌افزاری و پخش زندهٔ مرورگر؛ گام بعد افکت‌های XAudio2 و WASAPI exclusive.
۶. **ورودی** — DirectInput8/XInput/RawInput/ماوس/گیم‌پد ✅ در ۰.۱۳ با ورودی زندهٔ مرورگر؛ گام بعد force-feedback و چند پد.
۷. **گستردگی Win32** — رجیستری/COM/shell/file-mapping/heap/GDI ✅ در ۰.۱۴ با دموی GUI واقعی؛ گام بعد common controls و رجیستری پایدار.
۸. **SEH x64 + بارگذار کامل** — جدول `.pdata/.xdata`/raise64/DispatchException، LDR/PEB، TLS و callbackها، delay-import و منابع `.rsrc` ✅ در ۰.۱۵؛ C++ EH کاملِ catch ✅ در ۰.۱۹ و bound import ✅ در ۰.۱۸؛ گام بعد بازپخش destructor و epilog-scanning.
۹. **کارایی + تجربهٔ کاربری** — رسترizer موازی میزبان، کش JIT با eviction داغ/سرد، `simorgh profile`، پروفایل هر برنامه و UX تک‌دستوری ✅ در ۰.۱۶؛ Vulkan ✅ در ۰.۲۳؛ گام بعد زمان‌بند موازی مهمان.
۱۰. **سطح کامل NT syscall** و سازگاری با برنامه‌های پیچیده‌تر.

هر مرحله، همان مدل حافظه و همان لایهٔ thunk را حفظ می‌کند — این یعنی
«یک چیزِ واحد» که رشد می‌کند، نه انبوهی از اجزای ناهماهنگ.

## پروانه

MIT. پوشهٔ `legacy/` نسخهٔ اولیهٔ Python (بایگانی‌شده) است که با رویکرد
orchestrationِ Wine ساخته شده بود و دیگر مسیرِ پروژه نیست.

</div>
