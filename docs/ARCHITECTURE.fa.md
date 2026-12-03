<div dir="rtl">

# معماری سیمرغ (نسخهٔ Rust — 0.9)

این سند طراحیِ هستهٔ یکپارچهٔ سیمرغ را توضیح می‌دهد: چرا این‌گونه ساخته شده،
اجزا چگونه با هم کار می‌کنند، و مسیر رشد چیست. اصلِ حاکم بر طراحی، درخواستِ
کاربر است: **«یک چیزِ واحد، تماماً Rust، بدون Wine، از صفر.»**

## ۱. چرا بازنویسی از صفر؟

نسخهٔ اولیهٔ Python (در `legacy/`) یک «ارکستریتور» بود: Wine/Proton/Hangover/
DXVK را کنار هم می‌چید. کاربر آن را رد کرد — «درایورها و اجزا شلوغ،
بهینه‌نشده و گیج‌کننده‌اند؛ یک چیز واحد می‌خواهم.» بنابراین نسخهٔ 0.3 کل
مسیرِ ترجمه را **خودش** پیاده می‌کند:

- بدون Wine، بدون Proton، بدون مترجم خارجی.
- یک کریتِ Rust با **صفر وابستگی** (فقط `std`). ساخت کاملاً آفلاین.
- یک باینریِ واحد (`simorgh`) با یک مدل حافظهٔ مشترک.

پروژه‌های موجود (Wine، FEX، Box64، Hangover) فقط **الگوی معماری** هستند:
ایدهٔ «thunk کردنِ فراخوانیِ مهمان به کتابخانهٔ میزبان» از FEX/Hangover
الهام گرفته، اما پیاده‌سازی بومی و یکپارچه است.

## ۲. خط لولهٔ واحد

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

همهٔ اجزا روی یک `GuestMemory` کار می‌کنند. این یعنی بارگذار، مفسر و لایهٔ
Win32 هیچ «مرزِ فرآیندی» یا RPC ندارند — همه در یک فضای آدرسِ مهمان و یک
فرآیندِ میزبان‌اند. این همان «یکپارچگی» است که کاربر خواست.

## ۳. مدل حافظه (`memory.rs`)

- فضای آدرسِ ۶۴ بیتیِ مهمان با صفحه‌های ۴KiB تُنُک. صفحه‌ها در یک
  `Vec<Box<[u8;4096]>>` با اندیسِ پایدار نگه‌داری می‌شوند و نگاشتِ
  «پایهٔ صفحه → اندیس» با یک `HashMap` و هشِ سریعِ Fx-style انجام می‌شود.
- یک **کشِ صفحهٔ مستقیم‌نگاشت با ۶۴ خانه** (`Cell<CacheEntry>`) دسترسیِ رایجِ
  «همان صفحه» را به یک اندیسِ آرایه تبدیل می‌کند — بدون هش برای واکشی دستور و
  ترافیک پشته. این کش فقط سمتِ خواندن را پر می‌کند و سربارِ نگه‌داریِ اضافه ندارد.
- بارها/ذخیره‌های ۸/۱۶/۳۲/۶۴/۱۲۸ بیتی در مسیرِ تک‌صفحه‌ای **بدون تخصیص**اند؛
  دسترسیِ عبوری از مرزِ صفحه به مسیرِ کُندِ bulk برمی‌گردد.
- پشتیبانی از image base بالا (مثل `0x1_4000_0000`) بدون تخصیص گیگابایتی.
- خواندنِ آدرسِ نگاشت‌نشده صفر برمی‌گرداند (رفتارِ قابل‌اتکا برای تست).
- این مدل بین CPU، بارگذار PE و لایهٔ Win32 مشترک است.

### کارایی

سه لایه بهینه‌سازی (Vec صفحه‌ها + هشِ Fx + کشِ مستقیم‌نگاشت) به‌همراه واکشیِ
مستقیمِ دستور، حلقهٔ محکِ ۵ میلیون تکراری را از **۱.۹۳ MIPS** به **~۱۷–۲۰ MIPS**
رساند (~۹ برابر). درستیِ خروجی (مجموع ۱..۵M به پیمانهٔ ۲³²) حفظ شد. یک تستِ
اختصاصی (`cache_eviction_correct`) صحتِ کش را زیرِ برخوردهای شدید تأیید می‌کند.

## ۴. مفسر x86-64/x86 (`cpu.rs`)

- رمزگشایی prefix/REX، ModRM + SIB + RIP-relative؛ حالت ۱۶ بیتیِ عملوند (66)
  و ثبات‌های بایتِ بالا (AH/CH/DH/BH در برابر SPL/BPL/SIL/DIL با REX).
- ALU با پرچم‌های دقیق (CF/PF/AF/ZF/SF/DF/OF)، شیفت‌ها و چرخش‌ها
  (SHL/SHR/SAR/ROL/ROR/RCL/RCR)، IMUL/MUL/DIV/IDIV.
- Jcc/SETcc/CMOVcc، CALL/RET/PUSH/POP، LEA، MOVZX/MOVSX/MOVSXD، SYSCALL.
- عملیات رشته‌ای با REP/REPE/REPNE (MOVS/STOS/LODS/CMPS/SCAS)، عملیات بیتی
  (BT/BTS/BTR/BTC، BSF/BSR، TZCNT/LZCNT/POPCNT)، SHLD/SHRD، XADD/CMPXCHG/BSWAP،
  LOOP/JRCXZ، ENTER/LEAVE، PUSHF/POPF/SAHF/LAHF، CPUID/RDTSC.
- **SSE2/SSSE3/SSE4.1 کاملِ بسته‌ای (v0.9)**: ثبات‌های XMM، جابه‌جایی
  (MOVSS/MOVSD/MOVAPS/MOVUPS/MOVDQA/MOVDQU/MOVD/MOVQ)، حساب بسته‌ای و اسکالر
  (ADDPS/MULPS/… و ADD/SUB/MUL/DIV/SQRT/MIN/MAX)، shuffle/unpack
  (SHUFPS/PSHUFD/UNPCK*)، مقایسه (CMPPS/UCOMISD/COMISS)، pack/shift
  (PACKSS/PACKUS/PSLL/PSRL/PSRA)، اشباع (PADDSUB/PSUBUS)، PSHUFB/PALIGNR/PTEST،
  ROUND/BLEND/DPP، تبدیل‌ها (CVTPS2DQ/CVTDQ2PS/CVTSI2SD/…) و منطق بسته‌ای
  (PXOR/PAND/POR/PANDN/PCMPEQ). مفسر در `src/sse.rs`؛ emission بومی در JIT.
- **حالت اجرای ۳۲ بیتی** (`mode=32`): آدرس‌دهی مطلق، پشتهٔ ۴ بیتی، INC/DEC
  تک‌بایتی، و قرارداد **stdcall** برای thunkها (پاک‌سازیِ آرگومان توسط callee).
- **نکتهٔ درستی۱:** در حالت long، `FF /2 CALL`، `FF /4 JMP` و `FF /6 PUSH`
  حتی بدون REX.W عملوندِ ۶۴ بیتی دارند (باگِ مرجع که اصلاح شد).
- **نکتهٔ درستی:** ABI ویندوز x64 آرگومان‌ها را در RCX/RDX/R8/R9 می‌گذارد
  (نه RBX)؛ `WriteFile` باید شمارنده را در `lpNumberOfBytesWritten` (R9) بنویسد.
- مفسر روی **هر معماری میزبان** اجرا می‌شود (x86-64، ARM64، …) چون semanticsِ
  x86 را در Rust خالص اجرا می‌کند. این یعنی روی ARM64 هم بدون شبیه‌سازِ خارجی کار
  می‌کند — همان هدفی که FEX/Box64 دنبال می‌کنند، اما یکپارچه.

## ۵. بارگذار PE (`pe.rs`)

- تحلیل DOS/COFF/optional header، جدول بخش‌ها، import directory و IAT،
  و **جدول export** (نام/ordinal/forwarder) برای DLLها (v0.7).
- تشخیص معماری از فیلد machine: x86/x64/ARM64/ARM64EC (تشخیص CHPE).
- نگاشت تصویر در image base ترجیحی؛ پرکردن دُمِ مجازی بخش‌ها با صفر.
- **بارگذار پویا (`loader.rs`, v0.7)**: جدول ماژول‌ها (EXE+DLL)، بارگذاری
  DLL از دیسک با حل بازگشتی وابستگی‌ها، relocation در base غیرترجیحی،
  `DllMain(ATTACH/DETACH)`، refcount، و `LoadLibrary/GetProcAddress/
  FreeLibrary/GetModuleHandleEx`. importها اول به export ماژول‌های مهمان،
  سپس به thunkهای بومی نگاشت می‌شوند؛ DLLهای سیستمی handle مصنوعی می‌گیرند.

## ۶. لایهٔ Win32 و پل syscall (`win32.rs`)

- به‌جای بارگذاری DLL واقعی (کاری که Wine می‌کند)، importهای PE به
  **thunk** نگاشت می‌شوند: آدرس‌های مصنوعی در ناحیهٔ `0x0000_7F00_0000_0000`
  برای x64 و `0x7F00_0000` برای x86 (چون مهمان ۳۲ بیتی نمی‌تواند آدرسِ بالا را
  خطاب کند). وقتی مهمان یکی از این آدرس‌ها را CALL می‌کند، CPU به پیاده‌سازیِ
  بومیِ Rustِ آن API دیسپچ می‌کند.
- آرگومان‌ها با توجه به حالت مهمان خوانده می‌شوند: x64 از RCX/RDX/R8/R9 و
  x86 از پشتهٔ بالای آدرسِ بازگشت (stdcall). شمارِ آرگومانِ هر API برای
  پاک‌سازیِ پشته در `stdcall_nargs` نگه‌داری می‌شود.
- APIهای فعلی: `WriteFile`, `ExitProcess`, `GetLastError`, `SetLastError`,
  `GetStdHandle`, `VirtualAlloc`, `VirtualFree`, `GetModuleHandleA/W`,
  `GetProcessHeap`, `HeapAlloc`, `HeapFree`.
- importهای ناشناخته به stub با هشدار نگاشت می‌شوند (بازگشت ۰) تا برنامه
  به‌جای کرش، به‌صورت graceful تنزل کند.
- پل syscall به سبک NT: `RAX`=شماره، آرگومان‌ها RDI/RSI/RDX/R10/R8/R9؛
  شماره‌های ۱=`write`، ۲=`exit`، ۳=`alloc`.

## ۷. درستی و تست

هستهٔ الگوریتمی ابتدا با یک هارنسِ مرجعِ Python راستی‌آزمایی شد و سپس
به‌طور وفادار به Rust پورت شد. خودِ Rust نیز کامپایل و اجرا شد:

- **۱۴ تست end-to-end** (`selftest`): حلقه/پرچم، hello از طریق thunk،
  فاکتوریل با CALL/RET/IMUL، پل syscall، دستورات توسعه‌یافته، SBB/ADC،
  PE سرتاسری، hello از طریق جدول import واقعی، **REP MOVSB**، **SSE2 اسکالر**،
  و **PE32 با stdcall**.
- **۱۴۸ تست واحد** (memory/pe/win32/cpu/x87/sse/sched/seh/window/loader/jit/gdi/ddraw/d3d7/d3d9/audio — شامل
  چرخش‌ها، رشته‌ای، بیتی، x87 (۱۴)، relocation (۳)، فایل I/O (۵)،
  ریسمان/همگام‌سازی (۹)، SEH (۴)، پنجره (۲)، بارگذار DLL (۴)، حالت ۳۲ بیتی، صحتِ کش،
  **۱۷ تست SSE بسته‌ای**، **۳۰ تست هم‌ارزی تفاضلی JIT↔مفسر** x64+x86+SSE،
  و **۱۹ تست گرافیک**: gdi (۵: BitBlt/StretchBlt/TextOut/brush)، ddraw (۳: QI/refcount،
  surface/lock/blt/flip، palette)، d3d7 (۵: clear، مثلث RHW، z-buffer، quadِ بافت‌دار، تبدیل‌ها)،
  d3d9 (۶: create/QI، clear+present، مثلث RHW، vertex-buffer، بافت+sampler، تبدیل WORLD)،
  و **۶ تست صدا**: create/QI، میکسر سینوسی دقیق، Lock/Play/position، volume/pan، XAudio2 submit/state، WAV roundtrip)
  + **۱۵ تست integration** (اجرای
  نمونه‌های همراه، رندر بازی، هم‌ارزی JIT روی PE واقعی، ریسمان با IAT واقعی،
  EXE ← IAT ← DLL واقعیِ روی دیسک، و **پذیرشِ D3D7: یک PE32 که DD7+D3D7 را
  از IAT/COM می‌راند و پیکسلِ flip‌شده را خودآزمایی می‌کند**، و **پذیرشِ D3D9:
  یک PE32 که D3D9 را از IAT/COM می‌راند و پیکسلِ Present‌شده را خودآزمایی می‌کند**، و **پذیرشِ DirectSound:
  یک PE32 که DirectSound8 را از IAT/COM می‌راند و بافرِ PCM را Lock/Play/position/readback می‌کند**).
- مجموعاً **۱۷۷ تست، همگی پاس**.

## ۷.۵. JIT بلوکی و نمایشگر زنده (نسخهٔ 0.4)

**JIT (`src/jit.rs`):** یک dynarecِ هم‌معماری روی میزبان x86-64. هر بلوک پایه
(تا ۶۴ دستور) به کد بومی ترجمه می‌شود؛ ثبات‌های مهمان در `JitCtx` و پرچم‌ها در
EFLAGS میزبان نگه داشته می‌شوند. حافظهٔ اجرایی با `mmap` (RW→RX) و یک استخر
۱۶ MiB مدیریت می‌شود. کشِ بلوک بر اساس rip است و پیش از هر dispatch امضای
`sig_len` بایتی بازبینی می‌شود تا کد خود-تغییردهنده (SMC) تشخیص داده شود.
دستورهای پشتیبانی‌نشده به مفسر برمی‌گردند (fallback). روی میزبان غیر x86-64
کل مسیر به مفسرِ قابل‌حمل سوئیچ می‌شود.

**حالت ۳۲-بیتی (v0.8):** همین dynarec برای مهمان x86 هم کار می‌کند — عملگرها
۳۲-بیتی با zero-extend، آدرس مؤثر و RSP در ۴ GiB wrap می‌شوند، push/call/ret
چهاربایتی‌اند، `0x40–0x4F` به INC/DEC دیکد می‌شود (نه REX)، rm=5/mod=0 آدرس
مطلق disp32 است، و پیشوندهای FS/GS بلوک را به مفسر برمی‌گردانند (TEB/SEH).
اندازه‌گیری: **۱۲۳۵ MIPS** روی حلقهٔ محک ۳۲-بیتی (~۶۴× مفسر)، صفر fallback.

**SSE بسته‌ای در JIT (v0.9):** دستورهای XMM به‌صورت بومی emit می‌شوند
(`emit_sse`): چون ISA مهمان و میزبان یکی است، بایت‌های opcode مهمان عیناً
نشر می‌شوند و فقط عملوندها به `movdqu` از/به `JitCtx.xmm` (آفست ۲۵۶) و
spill slot پشته نگاشت می‌گردند. چهار گونه: load/store/arith/shift-group؛
حافظه از طریق `load128/store128` میزبان. SSSE3/SSE4.1 با CPUID میزبان
دروازه می‌شوند (اگر نبود، بازگشت به مفسر). اندازه‌گیری: **~۱۱۰۰ MIPS** روی
حلقهٔ داغ SSE (~۹۵× مفسر)، **صفر fallback**؛ ۱۰ تست هم‌ارزی تفاضلی.

**زنجیرهٔ بلوک:** پرش‌های رو به عقب (حلقه‌ها) به‌جای بازگشت به دیسپچر، مستقیماً
به ابتدای بلوک می‌پرند (`chain_self`) و فقط یک بررسی بودجهٔ گام انجام می‌دهند.
این رفت‌وبرگشت دیسپچر را حذف می‌کند و شتاب را از ~۱۱ به **۱۲۲۰ MIPS** می‌رساند
(~۶۸× مفسر). بنچمارک: `tools/bench_jit.rs`.

**نمایشگر (`src/display.rs`):** مهمان یک فریم‌بافر RGBA8 را رندر و هر فریم
`SimorghPresent` را صدا می‌زند؛ میزبان آن را در `Arc<Mutex<DisplayShared>>`
کپی و با یک سرور HTTP فقط-std (`TcpListener`+`thread`) روی `0.0.0.0:port`
سرو می‌کند. صفحهٔ canvas مرورگر `/fb` را poll و رسم می‌کند و کیبورد را به
`/key` می‌فرستد. FPS از مهر زمانی میزبانِ presentها محاسبه می‌شود. thunkهای
زمان‌بندی (`QueryPerformanceCounter`/`Sleep`) و ورودی (`GetAsyncKeyState`/
`SimorghGetKeys`) ضربان‌سازی ۱۲۰ FPS و تعامل را ممکن می‌کنند.

## ۷.۶. گرافیک نرم‌افزاری: GDI + DirectDraw + D3D7 (نسخهٔ 0.10)

سه ماژولِ تازه اولین پیکسل‌های واقعیِ بازی را ممکن می‌کنند:

- **`src/gdi.rs`** — `gdi32`: CreateCompatibleDC/CreateDIBSection/SelectObject/
  BitBlt/StretchBlt/PatBlt/SetPixel/GetPixel/TextOutA (فونت ۵×۷)/CreateSolidBrush/
  GetStockObject/GetDeviceCaps. ROPهای رایج، brushِ سالید با رنگِ درست، و
  DIBهای ۱۵/۱/۳۲ بیتی با ماسک‌های XRGB/ARGB/565/555.
- **`src/ddraw.rs`** — `IDirectDraw7`/`IDirectDrawSurface7`/`IDirectDrawPalette`:
  CreateSurface (primary+backbuffer)، Lock/pitch، Blt (COLORFILL/SRCCOPY)، Flip،
  palette، GetDC. مسیر COM با thunkهای `2000 + kind*100 + slot` و vtable مهمان؛
  اسلات‌ها طبق ABI واقعی Wine و out-params با عرضِ اشاره‌گرِ درست (x86/x64).
- **`src/d3d7.rs`** — `IDirect3D7`/`IDirect3DDevice7`: رسترizer نرم‌افزاری با
  تبدیل world/view/proj، viewport، z-buffer، رنگ رأس، بافت (MODULATE/SELECT/ADD/
  BLEND)، نورپردازی، cull، alpha-test/blend. DrawPrimitive/DrawIndexedPrimitive،
  SetTransform/SetViewport/SetRenderState/SetTexture/SetTextureStageState/SetLight.

**اثبات:** تستِ پذیرشِ `pe32_d3d7_triangle_via_iat` یک PE32 واقعی را از IAT و
vtableهای COM می‌راند و پیکسلِ رندرشده را بررسی می‌کند. دموی زندهٔ
`examples/d3d7demo.exe` (سازنده `tools/gen_d3d7demo.rs`) مکعبِ چرخانِ رنگ‌رأس +
quadِ بافت‌دارِ شطرنجی را در ۳۲۰×۲۴۰ با Flip به نمایشگر می‌دهد؛ endpoint تازهٔ
`/png` اسکرین‌شاتِ قابل‌راستی‌آزمایی می‌دهد (`examples/d3d7demo_frame.png`).

## ۷.۷. گرافیک D3D9 نرم‌افزاری (نسخهٔ 0.11)

ماژولِ `src/d3d9.rs` هفت رابطِ COMِ D3D9 را روی رسترizerِ مشترکِ مرحلهٔ ۴
پیاده می‌کند: IDirect3D9، IDirect3DDevice9، IDirect3DSurface9،
IDirect3DTexture9، IDirect3DVertexBuffer9، IDirect3DIndexBuffer9 و
IDirect3DSwapChain9. چون Device9 صد و نوزده اسلات دارد، مسیرِ COMِ جداگانه
`COM9_BASE=3000` با گامِ ۲۰۰ (`3000 + kind*200 + slot`) ساخته شد تا با
ddraw (`2000..2600`) تداخل نکند؛ اسلات‌ها و تعدادِ آرگومان‌ها دقیقاً از
`STDMETHOD`های Wine استخراج شدند. Device9 با بوت‌استرپِ `d3d7::create_device`
ساخته می‌شود و `Present` از `ddraw::present_surface` بهره می‌برد.
پوشش: BeginScene/EndScene، Clear، DrawPrimitive(UP)/DrawIndexedPrimitive(UP)،
SetTransform/SetViewport/SetRenderState/SetTexture/SetSamplerState،
SetStreamSource/SetIndices/SetFVF، CreateTexture/CreateVertexBuffer/
CreateIndexBuffer، surface/LockRect و swapchain/Present. بایت‌کدِ SM2/SM3
ذخیره می‌شود ولی هنوز اجرا نمی‌شود (fallback به fixed-function).
**اثبات:** `pe32_d3d9_triangle_via_iat` + دموی `examples/d3d9demo.exe`
(سازنده `tools/gen_d3d9demo.rs`، مکعبِ چرخان + quadِ بافت‌دار، ~۳۳ FPS،
تصویر `examples/d3d9demo_frame.png`).

## ۷.۸. صدای نرم‌افزاری: DirectSound + XAudio2 + winmm (نسخهٔ 0.12)

ماژولِ `src/audio.rs` سه خانواده API را روی یک **میکسر نرم‌افزاری مشترک**
پیاده می‌کند: DirectSound8 (IDirectSound8/IDirectSoundBuffer8)، XAudio2 2.7
(IXAudio2/SourceVoice/MasteringVoice) و winmm (waveOut/PlaySound/timeGetTime).
میکسر PCM مهمان را با resampling خطی، volume/pan (تبدیل dB)، loop و صفِ
سگمنت به ۱۶-بیت استریو ۴۴۱۰۰Hz mix می‌کند. بافر DirectSound یک
allocation واقعی در حافظهٔ مهمان است که `Lock` نمایان می‌کند، پس میکسر دقیقاً
همان را می‌خواند که مهمان نوشت. مسیرِ COMِ جداگانه `COMA_BASE=5000` گامِ ۱۰۰
(`ComObj.kind=20+kind`)؛ اسلات‌ها و nargs دقیقاً از `dsound.h`/`xaudio2.idl`/
`mmsystem.h` Wine. ساعتِ میکسر دیواری است و از مسیرهای present و APIهای صوتی
tick می‌شود. خروجی: endpointهای `/audio` (PCM جریانی با هدر X-Audio-Total/
Base/Rate) و `/audio.wav` + پخش Web Audio در مرورگر، و dump فایل WAV با
`SIMORGH_AUDIO_DUMP`. **اثبات:** `pe32_dsound_buffer_via_iat` + دموی
`examples/dsounddemo.exe` (ملودیِ ۸ نتی + نمایشگرِ نوارهای نت، ~۵۴ FPS؛
artifact `examples/dsounddemo.wav` و تصویر `examples/dsounddemo_frame.png`).
محدودیت: افکت‌های XAudio2/DirectSound3D و کدک‌های ADPCM/WMA پردازش نمی‌شوند.

## ۸. نقشهٔ راه (صادقانه)

رسیدن به «اجرای هر نرم‌افزار ویندوز» کاری در مقیاسِ Wine (میلیون‌ها خط کد،
۳۰ سال) است. سیمرغ یک پایهٔ واقعی است و این‌گونه رشد می‌کند (جزئیاتِ ۱۰
مرحله در `docs/PLAN.fa.md`):

۱. گسترش سطح Win32 (فایل/حافظه/رجیستری/پردازش) به‌صورت بومی.
۲. گسترش پوشش JIT (REP/STOS، شیفت حافظه‌ای) برای fallback صفر — SSE بسته‌ای ✅ در v0.9.
۲.۵. لایهٔ گرافیک: GDI/DDraw/D3D7 نرم‌افزاری ✅ در v0.10؛ گام بعد D3D8/9 (مرحلهٔ ۵).
۳. شتابِ ARM64 روی میزبان ARM64 ✅ در v0.20 و اجرای بومی + کراس‌بیلد ✅ در v0.21؛ گام بعد اجرای مهمانِ ARM64 و AVX/AVX-512.
۴. لایهٔ گرافیکیِ کامل: نگاشت DXGI/Direct3D به Vulkan میزبان.
۵. سطح کامل NT syscall و سازگاری با برنامه‌های پیچیده.

(مفسر x86 ۳۲ بیتی و SSE2 در 0.3؛ JIT بلوکی، زنجیرهٔ بلوک، نمایشگر زنده و
بازیِ ۱۲۰ فریمی در 0.4؛ SSE بسته‌ای کامل + JIT آن در 0.9 پیاده‌سازی شدند.)

هر مرحله همان «یک چیزِ واحد» را حفظ می‌کند.

## ۹. ساخت

فقط به Rust نیاز است؛ چون هیچ کریت خارجی وجود ندارد، ساخت آفلاین است:

</div>

```bash
cargo build --release     # یا ./install.sh
cargo test                # تست‌ها
simorgh selftest          # تست‌های داخل باینری
```

### ورودی (`src/input.rs`) — مرحلهٔ ۷
ماژولِ `src/input.rs` ورودیِ کامل را روی یک **snapshot مشترک** (`Cpu::input`)
پیاده می‌کند. نمایشگرِ زنده کدِ خامِ کلیدِ ویندوز (`POST /vk`)، موقعیت/دکمه/اسکرول
ماوس (`/mouse`/`/wheel`) و گیم‌پدِ standard-mapping (`/pad`) را می‌فرستد؛
`input::refresh` آن‌ها را به snapshot کپی می‌کند و **همهٔ APIها همان را می‌خوانند**
(DirectInput8، XInput، user32، RawInput) — پس تستِ headless دقیقاً همان مسیرِ
دمویِ زنده را می‌راند. مسیرِ COMِ جداگانه `COMI_BASE=6000` با گامِ ۱۰۰
(`ComObj.kind=30+kind`)؛ اسلات‌ها و تعدادِ آرگومان دقیقاً از `dinput.h`/`xinput.h`
Wine استخراج شده‌اند. جدولِ VK→DIK حالتِ کیبوردِ ۲۵۶-بایتی را می‌سازد؛ ماوس دلتای
تجمعی می‌دهد؛ DIJOYSTATE از گیم‌پد پر می‌شود. پنجره (`window::pump_input`) لبه‌های
کیبورد را به WM_KEYDOWN/UP/CHAR/SYSKEY، ماوس را به WM_MOUSEMOVE/دکمه/wheel و
WM_INPUT (وقتی RawInput ثبت شده) نگاشت می‌کند. force-feedback پذیرفته ولی رندر
نمی‌شود؛ action-map/buffered تهی برمی‌گردند.

### گستردگی Win32 (`src/registry.rs`/`src/com.rs`/`src/shell.rs`) — مرحلهٔ ۸
سه ماژولِ تازه سطحِ Win32 را برای برنامه‌های غیربازی کامل می‌کنند. **رجیستری**
(`registry.rs`) یک درختِ حافظه‌ای روی `Cpu` است (`nodes: HashMap<path, RegNode>`،
`handles: HashMap<HKEY, path>`) که با کلیدهای واقعیِ ویندوز seed می‌شود (DirectX
Version، Windows NT CurrentVersion، MachineGuid، Shell Folders، CentralProcessor).
advapi32 کامل A/W: open/create/query/set/delete/enum/info/close. **COM** (`com.rs`)
CoInitialize/CoInitializeEx را با شمارشِ ارجاع و مدلِ apartment پیاده می‌کند؛
`CoCreateInstance` با Data1ِ CLSID، شیءِ DirectDraw/DirectSound8/DirectInput8/
Direct3D9 را از کارخانه‌های نرم‌افزاریِ موجود می‌سازد؛ CoTaskMemAlloc/Free/Realloc
روی `Cpu.taskmem`؛ یک شیءِ **IMalloc** واقعی با vtable در مسیرِ COMِ جداگانه
`COMC_BASE=6300` (`ComObj.kind=40`). **shell** (`shell.rs`) CSIDL/KNOWNFOLDERID را
به پروفایلِ sandbox زیر CWD نگاشت می‌کند، پوشه‌ها را می‌سازد و مسیرِ ویندوزی
برمی‌گرداند که `map_guest_path` دوباره به همان پوشهٔ میزبان resolve می‌کند.
`dispatch_sys` در win32 هم file-mapping (بافرِ مهمان + write-back)، heapهای متعدد،
env/dir/attrs/time/names و تبدیل UTF-8↔UTF-16 را پوشش می‌دهد.
**DC پنجره**: `window_dc` برای هر پنجره یک DIB+DC می‌سازد؛ `present_window` در
EndPaint/ReleaseDC پیکسل‌ها را به نمایشگر زنده blit می‌کند (اگر نمایشگر init نشده
باشد به اندازهٔ پنجره init می‌شود) — پس برنامهٔ کاملاً GDI هم دیده می‌شود.
**زمان‌بند**: threadِ مسدود در `GetMessage` با نمایشگرِ زنده deadlock نیست؛
`schedule` یک deadlineِ تناوبی ۱۶ms می‌دهد و ورودیِ میزبان را poll می‌کند.

### SEH x64 + بارگذار کامل (`src/unwind.rs`/`src/ldr.rs`/`src/rsrc.rs`) — مرحلهٔ ۹
**unwind.rs** موتورِ SEH جدولیِ x64 است. `FuncTable {base, entries, va}` روی
`Cpu.func_tables` ثبت می‌شود (از `.pdata` هنگام load، یا `RtlAddFunctionTable`).
`lookup(pc)` بازهٔ `RUNTIME_FUNCTION` را می‌یابد؛ `decode_unwind` بایت‌های
`UNWIND_INFO` (version/flags/SizeOfProlog/CountOfCodes/FrameRegister) و آرایهٔ
`UNWIND_CODE` را می‌خواند و همهٔ UWOPها را اعمال می‌کند: PUSH_NONVOL،
ALLOC_SMALL/LARGE، SET_FPREG، SAVE_NONVOL(_FAR)، SAVE_XMM128(_FAR)،
PUSH_MACHFRAME و chaininfo. `virtual_unwind` وضعیتِ CONTEXT را به فریمِ
بالاتر می‌برد (RIP=آدرسِ بازگشت، RSP/ثبات‌های non-volatile بازیابی). `dispatch`
دوستوره‌ای است: دورِ اول فریم‌ها را راه می‌رود و فیلترِ `__except` را (از
`SCOPE_TABLE` در HandlerData) صدا می‌زند تا یکی `EXCEPTION_EXECUTE_HANDLER`
بدهد؛ دورِ دوم `__finally`ها را با پرچمِ UNWINDING اجرا می‌کند و در فریمِ هدف
RIP/RSP را به بدنهٔ `__except` می‌برد (`restore_context64` → `redirect_rip`).
هندلرهای زبانیِ MSVC شبیه‌سازی می‌شوند نه اجرا؛ `FuncInfo` با magic
`0x19930520` (C++) تشخیص داده می‌شود. `step_guarded` خطاهای CPU (تقسیم بر
صفر/INT3/opcode نامعتبر) را وقتی `.pdata` پوشش دهد به `dispatch_fault` می‌برد.
CONTEXT کاملِ x64 (۰x4D0 بایت) شامل XMMها ساخته/بازیابی می‌شود.
**ldr.rs** `PEB.Ldr` را می‌سازد: `PEB_LDR_DATA` با سه لیستِ حلقوی
InLoadOrder/InMemoryOrder/InInitializationOrder و `LDR_DATA_TABLE_ENTRY`
(DllBase/EntryPoint/SizeOfImage/FullDllName/BaseDllName به‌صورت UNICODE_STRING).
`sync` با هر load/free بازسازی می‌کند؛ ntdll+kernel32 در `init_process` seed
می‌شوند و importهای builtin نیز handle می‌گیرند. `pc_to_module` برای
`RtlPcToFileHeader`.
**rsrc.rs** درختِ سه‌سطحیِ `.rsrc` (type→name/ID→language) را در حافظهٔ مهمان
می‌پیماید. `ResRef {module, data_rva, size}` با handleهای میزبانی
(`next_res=0x7000_0000`)؛ `lock` بایت‌ها را یک‌بار به guest map می‌کند.
`load_string` بلوکِ `(id>>4)+1` و خانهٔ `id&15` را می‌خواند؛ `load_icon`
بهترین ورودیِ `RT_GROUP_ICON` را انتخاب و DIB آن را (۱/۴/۸/۲۴/۳۲-بیتی با
پالت و ماسک AND) به ARGB رمزگشایی می‌کند؛ `load_bitmap` یک `gdi::Bitmap`
ثبت می‌کند؛ `version_info`/`ver_query` درختِ `VS_VERSIONINFO` را برای
`VS_FIXEDFILEINFO` و رشته‌های StringFileInfo/VarFileInfo می‌پیمایند.
**TLS** در sched.rs: `TlsModule` به‌ازای هر image با دایرکتوری TLS؛
`init_tls_module` ایندکس را به `_tls_index` می‌نویسد، بلوکِ هر ریسمان را در
`teb+0xA00` (آرایهٔ `ThreadLocalStoragePointer`) می‌گذارد و callbackها را با
دلیلِ ATTACH اجرا می‌کند؛ `spawn_thread` بلوکِ ریسمانِ تازه + callback(2).
TlsAlloc همچنان آینهٔ `teb+0x800` را نگه می‌دارد. **delay-import** در pe.rs
(دایرکتوری ۱۳، attrs bit0=RVA) پارس و در `resolve_imports_at` زودتر bind
می‌شود (IAT + hmod). thunkهای ۳۳۹–۳۷۴ در win32 به این ماژول‌ها route می‌شوند.

### کارایی + تجربهٔ کاربری (`src/parallel.rs`/`src/profile.rs`/`src/appprofile.rs`) — مرحلهٔ ۱۰
**parallel.rs** مسیرِ داغِ تبدیلِ فریم‌بافر به RGBA را موازی می‌کند. چون
`GuestMemory` به‌خاطر کشِ `Cell`ـی `!Sync` است، `present_surface` ابتدا بایت‌های
surface را در یک `Vec<u8>` snapshot می‌کند (و پالت را برای ۸-بیتی)؛ سپس
`convert_to_rgba` باندهای سطری را با `std::thread::scope` به workerها می‌سپارد
(slice مشترکِ `&[u8]` برای خواندن، `chunks_mut` جدا برای نوشتن). `workers()` از
`available_parallelism` یا `SIMORGH_THREADS`؛ زیر ۳۲۷۸ پیکسل سریال می‌ماند.
`MaskDec` شیفت+بیتِ هر کانال را یک‌بار پیش‌محاسبه می‌کند (نه به‌ازای پیکسل) —
تبدیلِ ۱۰۲۴×۷۶۸ از ۶۷.۸ به ۱۳.۴ ms/frame رسید. موازی‌سازی روی *رسترizer میزبان*
است؛ زمان‌بندِ مهمان cooperative و قطعی می‌ماند.
**jit.rs (کش مقیاس‌پذیر):** هر `Block` یک `exec` دارد؛ `get_block` روی hit آن را
بالا می‌برد. هنگام پرشدنِ کش/pool، `evict_cold` داغ‌ترین نیمی را نگه می‌دارد و
کدِ ماشینشان را به pool تازه کپی می‌کند (self-chainها نسبی‌اند)؛ `evictions`،
`max_blocks` (پیش‌فرض ۸۱۹۲، `with_max_blocks` برای تست) و `hot_blocks(top)`.
**profile.rs:** `run_profiled` یک PE را با `cpu.profiling=true` اجرا می‌کند؛
`dispatch_thunk` هر فراخوانی را در `thunk_counts` می‌شمارد. `ProfileReport`
hotspotهای thunk (نام/درصد)، داغ‌ترین بلوک‌ها، زمان/MIPS، صفحات و ماژول‌ها را
با `render()` یا `to_json()` می‌دهد. **appprofile.rs** فایلِ `<exe>.simorgh`
(key=value، `#` کامنت) را برای run/game بار می‌کند؛ CLI اولویت دارد.
**pe.rs** `sniff_format` فرمتِ فایل را برای پیامِ خطای روشن تشخیص می‌دهد.

### WASAPI (`src/audio.rs`) — مرحلهٔ ۱۱
صدای مدرن ویندوز روی همان میکسر نرم‌افزاریِ مرحلهٔ ۶ ساخته شد. مسیرِ استاندارد:
`CoCreateInstance(CLSID_MMDeviceEnumerator)` → `IMMDeviceEnumerator::
GetDefaultAudioEndpoint` → `IMMDevice::Activate(IID_IAudioClient)` →
`IAudioClient::Initialize` (ساختِ یک voice با فرمتِ WAVEFORMATEX/EXTENSIBLE) →
`GetService(IID_IAudioRenderClient)` → `Start` → حلقهٔ `GetBuffer`/`ReleaseBuffer`
→ `Stop`. `GetBuffer` یک scratch مهمان برمی‌گرداند؛ `ReleaseBuffer` بایت‌ها را به
یک تخصیصِ پایدار کپی کرده به‌عنوان segment به voice می‌افزاید و موتور را به‌اندازهٔ
همان دوره پیش می‌برد (قطعی، قابل‌اثباتِ آفلاین). `IAudioCaptureClient` سکوت
(پرچم SILENT) می‌دهد و `IAudioClock` فرکانس/موقعیت را گزارش می‌کند.
**پنجرهٔ thunk:** کیندهای WASAPI (۷..۱۳) با stride ۱۰۰ از `COMA_BASE=5000` به
محدودهٔ input/COM سرریز می‌کردند، پس پنجرهٔ اختصاصی `COMW_BASE=6400` گرفتند؛
`dispatch_comw`/`comw_nargs` شناسه را به COMA معادل ترجمه و از `dispatch_coma`
بازاستفاده می‌کنند (QI/AddRef/Release + routing). `ComObj.kind=50+(kind-7)` بدون
تداخل با input (۳۰..۳۱) و IMalloc (۴۰). Initialize در ۳۲-بیتی دو آرگومان i64
(REFERENCE_TIME) دارد → ۸ اسلات dword (nargs=9 با this).
**میکسر:** `sample_at` نمونه‌های ۸/۱۶/۲۴/۳۲-بیتی صحیح و float32 را می‌خواند
(۲۴-بیتی sign-extend و >>8؛ float ×32767)؛ `Voice.float` برای shared-mode فلوت.

### فایل‌سیستم + bound import + حمل‌پذیری (`src/fs.rs`/`src/pe.rs`) — مرحلهٔ ۱۲
**fs.rs** شمارشِ دایرکتوری برای FindFirstFile/FindNextFile: `glob_match` یک
تطبیق‌دهندهٔ iterative با backtracking برای `*`/`?` (بدون regex)، `*.*` را همه
می‌گیرد؛ `enumerate` الگو را به (دایرکتوری، glob) می‌شکند، `.`/`..` را فقط در صورت
تطابق می‌افزاید و بقیه را به‌ترتیب نام مرتب می‌کند. `FindState` یک snapshot + cursor
است که در `cpu.finds` نگه داشته می‌شود؛ `write_find_data` ساختار ۳۱۸/۵۹۲ بایتی را
پر می‌کند (FILETIME از `systemtime_to_ft`). thunkهای ۳۷۵–۳۹۲ در win32 به
این ماژول و `std::fs` می‌روند (CreateDirectory/RemoveDirectory/DeleteFile/MoveFile/
CopyFile/GetFileSizeEx/SetFilePointerEx/SetEndOfFile).
**bound import:** pe.rs دایرکتوری ۱۱ را می‌خواند (`BoundImport {module, timestamp}`)؛
descriptorها پیوسته‌اند و رشته‌ها بعدشان می‌آیند (OffsetModuleName نسبی به base).
چون IAT با import معمولی bound است، binding یک passِ اعتبارسنجی است.
**حمل‌پذیری:** مفسر روی x86/x64/ARM64 یکسان اجرا می‌شود؛ `Jit::new` استخر RWX را
mmap می‌کند (قابل‌حمل). اجرای کد بومی روی x86-64 (`cfg!(target_arch="x86_64")`) و
AArch64 (`cfg!(target_arch="aarch64")`، از v0.20) فعال است؛ روی x86 (۳۲-بیتی)
`enabled=false` و `run_jit` به `cpu.run()` برمی‌گردد. روی ARM64، `ExecPool` پس از
نوشتنِ کد icache را با `__clear_cache` فلاش می‌کند. تستِ هم‌ارزی مفسر/JIT و اثباتِ
Unicorn/QEMU این را تأیید می‌کنند.

### C++ EH (`src/cxxeh.rs` + `src/unwind.rs`) — مرحلهٔ ۱۳
**cxxeh.rs** موتورِ تطبیق catch است. پرتاب C++ کد `۰xE۰۶D۷۳۶۳` دارد؛
`ExceptionInformation` چهارتاییِ {magic، pObject، pThrowInfo، imageBase} است.
`parse_thrown` از `ThrowInfo` (attributes@۰، pCatchableTypeArray RVA@۱۲)
به `CatchableTypeArray` (count سپس RVA[]) و `CatchableType` (properties@۰،
pType RVA@۴، PMD mdisp@۸، size@۲۰، copyctor RVA@۲۴) می‌رسد. نامِ
`TypeDescriptor` در x64 بعد از هدرِ ۱۶ بایتی است. چون آرایهٔ catchable از پیش
کلاس‌های پایه را با mdisp دارد، تطبیق = مقایسهٔ نامِ آراسته، بدون پیمایش runtime.
`find_handler` روی `FuncInfo3` (magic@۰، nTryBlocks@۱۲، pTryBlockMap@۱۶)،
`TryBlockMapEntry` (nCatches@۱۲، pHandlerArray@۱۶، stride ۲۰) و
`HandlerType` (adjectives@۰، pType@۴، disp@۸، handler@۱۲، stride ۲۰)
راه می‌رود؛ `pType==۰` یعنی catch(...)، bit۳ adjectives یعنی by-reference، و
شیء const به ارجاعِ غیر-const بسته نمی‌شود. `place_object` برای by-ref اشاره‌گرِ
`obj+mdisp` و برای by-value کپیِ `size` بایت (یا copy-ctor) می‌نویسد.
**unwind.rs:** `dispatch` کد C++ را به `dispatch_cxx` می‌فرستد. نکتهٔ کلیدی: در
`__CxxFrameHandler3/4` فیلد `HandlerData` در `UNWIND_INFO` یک **RVA به FuncInfo**
است (برخلاف `__C_specific_handler` که SCOPE_TABLE inline دارد)، پس ابتدا RVA خوانده
و به VA تبدیل می‌شود. establisher frame برای تابعِ بدون FP همان RSPِ پس از prolog
و برای FP-frame برابر `FP - frame_off` است؛ شیء در `establisher + dispCatchObj`
قرار می‌گیرد و `RIP=base+handler_rva`، `RSP=establisher` تنظیم می‌شود. thunkهای
۳۴۹/۳۵۰ فقط برای resolve import هستند. صداقت: try-state فعال ردیابی نمی‌شود و
بازپخش destructor/unwind-map و epilog-scanning هنوز کامل نیست.


### JIT بومیِ AArch64 (`src/jit_a64.rs` + `src/a64emu.rs`) — مرحلهٔ ۱۴ (v0.20)
**هدف:** آوردنِ مسیرِ dynarec به میزبانِ ARM64 تا مهمانِ x64/x86 روی Linuxِ ARM64
هم شتاب بگیرد (پیش از این فقط مفسرِ ~۱۶ MIPS داشت).
**encoder:** یک emitterِ کاملِ AArch64 — MOVZ/MOVK (imm۶۴)، ADD/SUB imm و shifted،
logical (AND/ORR/EOR/BIC/MVN)، LDR/STR unsigned-offset، UBFM/SBFM (LSL/LSR/ASR و
sign/zero-extend)، MUL/MADD/MSUB، CSEL/CSET/CSINC، STP/LDP pre/post/offset،
TBZ/TBNZ/CBZ/CBNZ/B.cond/B/BL/BLR/RET، و prologue/epilogue با `stp x19,x30`.
**translator:** هستهٔ x64/x86 (MOV/ALU/TEST/INC/DEC/NEG/NOT/LEA/PUSH/POP/CALL/RET/
JMP/Jcc/SETcc/CMOVcc/MOVZX/MOVSX، رجیستر و حافظهٔ ساده) به ARM64. ثبات‌های میزبان:
x19=ctx، A=x9، B=x10، R=x11، FL=x12 (پرچم‌های materialize‌شدهٔ x86)، T0/T1/T2 scratch.
پرچم‌ها از نتیجه و عملوندها بازسازی می‌شوند: ZF/SF/PF از R، CF با `cmp`+`cset`،
OF از `(a^b)&(a^r)`؛ ماسکِ ادغام ۰x۸C۵ (۰x۸C۴ برای INC/DEC که CF را حفظ می‌کنند).
حلقهٔ خود-زنجیر با شمارشِ گام و budget مثلِ backendِ x64. (در v0.20 شیفتِ متغیر،
SSE، x87 و رشته‌ها به مفسر برمی‌گشتند؛ شیفت در v0.21 و ALUِ ۸/۱۶ بیتی + هستهٔ SSE
در v0.22 پوشش داده شدند — پایین‌تر.)
**اثباتِ دوگانه:** (۱) مفسرِ کوچکِ AArch64 (`a64emu.rs`) همان بایت‌ها را روی هر میزبانی
اجرا می‌کند و ۱۰ تستِ هم‌ارزیِ تفاضلی با مفسرِ x86 سبز است؛ (۲) `tools/a64_verify.rs`
بلوک‌ها + ctx را dump و `tools/a64_unicorn_check.py` همان بایت‌ها را روی **Unicorn
(مدل CPUِ QEMU)** اجرا می‌کند — در v0.20 **۸/۸ بلوک** و اکنون **۲۰/۲۰ بلوک**
بایت-به-بایت یکسان، شامل حلقهٔ خود-زنجیر و SSE.
این یعنی encodings و معناشناسیِ پرچم‌ها ARM64ِ genuine هستند.
**صداقت:** در sandbox فقط x86-64 اجرا شده؛ صحتِ ARM64 با a64emu + Unicorn/QEMU اثبات
شد ولی اجرای بومی روی سخت‌افزارِ ARM64ِ واقعی و بنچمارکِ MIPS هنوز اندازه‌گیری نشده.


### اجرای بومیِ ARM64 و کراس‌بیلد — مرحلهٔ ۱۵ (v0.21)
**`run_a64_native`** (فقط روی `cfg!(target_arch="aarch64")`): ترجمهٔ بلوک → استخرِ
RWX (`ExecPool`، ۱۶ MiB، `mmap` با PROT_RWX) → `__clear_cache` برای فلاشِ icache
(لازمهٔ ARM64 چون نوشتنِ کد، کشِ دستور را نامعتبر نمی‌کند) → فراخوانیِ مستقیم با
`extern "C" fn(*mut JitCtx)` و x0=ctx. کشِ بلوک با کلیدِ RIP، بودجهٔ گام در
`CTX_BUDGET`، و `jit_dispatch_thunk`/`sched_tick` در مرزِ بلوک‌ها. `run_a64` روی
ARM64 بومی و روی بقیهٔ میزبان‌ها `run_a64_emu` را صدا می‌زند.

**زنجیرهٔ کراس‌بیلد:** mrustc کدِ C تولید می‌کند و آن را با `CC_aarch64_linux_gnu`
می‌سازد؛ `tools/arm64/cc-wrapper.py` آن را به `zig cc -target aarch64-linux-musl`
می‌رساند (پاسخ‌فایلِ `@args` باز می‌شود، پرچم‌های GCC-only حذف، و shim در link اضافه
می‌شود). سه مانع: asmِ AArch64 در `compiler_builtins` (غیرفعال +
`-mno-outline-atomics`)، فایلِ تولیدیِ `outlined_atomics.rs` (بازتولید شد)، و نبودِ
نام‌های `*64` گلیبک در musl (`tools/arm64/musl_shim.c`).

**ABI — دو نکتهٔ حیاتی که فقط روی ARM64ِ واقعی مهم‌اند:**
۱. helperهای حافظه (`h_load32`/`h_store32`) تابعِ `extern "C"` هستند و طبقِ AAPCS64
   ثبات‌های x9..x15 را خراب می‌کنند؛ چون A/B/R/FL/T0..T2 همه در همین بازه‌اند، هیچ
   مقدارِ زنده‌ای نباید از فراخوانیِ helper عبور کند. بنابراین پرچم‌ها **پیش از**
   `store_mem` منتشر می‌شوند و نتیجهٔ شیفت پس از پرچم‌ها ذخیره می‌شود.
۲. محاسبهٔ آدرس (`addr`) قبلاً از B به‌عنوانِ scratch استفاده می‌کرد و مقدارِ منبعِ
   زنده را خراب می‌کرد (`mov [ebx+16],eax` مقدارِ غلط می‌نوشت)؛ scratch به T0 رفت.
این دو در `a64emu` پنهان بودند چون فراخوانیِ helper در آن فقط x0/x1/x2 را مدل
می‌کند، نه clobberِ ثبات‌های caller-saved — درسی مهم دربارهٔ حدودِ اعتبارسنجیِ مفسری.

**پوششِ تازه:** SHL/SHR/SAR (C1/D1/D3، رجیستری و حافظه‌ای، شمارندهٔ صفر بی‌اثر،
CF = آخرین بیتِ خارج‌شده، OF=۰)، IMUL (`0F AF`/`69`/`6B` با SMULH/SMULL برای
سرریزِ علامت‌دار)، ADC/SBB با CFِ دو-مرحله‌ای. سه رفعِ رمزگذاری: فیلدِ opcode در
LSLV/LSRV/ASRV (`0x1AC02000`)، `HS` به‌جای `LO` پس از ADDS (C=۱ یعنی carry)، و
ماسکِ چرخشیِ UBFM در حالتِ LSL (`ROR(Ones(imms+1), immr)`).

**اثبات:** ۱۲/۱۲ بلوک روی Unicorn/QEMU یکسان؛ باینریِ واقعیِ ARM64 با
`tools/arm64_run.py` اجرا شد → ۱۰/۱۰ برنامه درست و ۶۸٫۸۳× شتابِ حلقهٔ داغ. نرخ‌ها
شبیه‌سازی‌شده‌اند نه سیلیکون؛ سنجهٔ مستقلِ سخت‌افزار ۳۶ دستورِ ARM64 per 3 guest insn.

### ALU هشت/شانزده-بیتی و هستهٔ SSE — مرحلهٔ ۱۶ (v0.22)

**عمومی‌سازیِ عرض:** همهٔ سازندگانِ پرچم و کمک‌تابع‌های ALU از `sf: bool` به
`sz: u8` (۱/۲/۴/۸) مهاجرت کردند. `flags_zsf_pf(sz)` بیتِ علامت را از `sz*8-1`
می‌خواند، `flags_cf_of(add, sz, keep_cf)` سرریز را در همان عرض می‌سنجد، و
`alu_compute` نتیجه را با `mask_of(sz)` می‌بُرد. برای ADC/SBB در عرض‌های زیر
۶۴ بیت، جمع در یک ثباتِ ۶۴ بیتی انجام و بیتِ `sz*8` به‌عنوان CF خوانده می‌شود
(دقیق‌تر و کوتاه‌تر از دو `ADDS`+`CSET`).

**دسترسیِ اندازه‌آگاه:** `load_op_reg`/`store_op_reg`/`load_rm`/`store_rm` تنها
راهِ خواندن/نوشتنِ عملوند هستند. نوشتنِ ۸/۱۶ بیتی با `BIC`ِ ماسک + `ORR`ِ مقدارِ
شیفت‌شده انجام می‌شود تا بقیهٔ ثباتِ ۶۴ بیتی حفظ شود. تابعِ `reg8(i, has_rex)`
تفاوتِ `AH/CH/DH/BH` (بدون REX، بایتِ بالا) و `SPL/BPL/SIL/DIL` (با REX) را
یک‌جا کدگذاری می‌کند؛ `MOVZX/MOVSX`، `SETcc` و `CMOVcc` هم از همین مسیر می‌روند.

**ترتیبِ حیاتی در شیفت:** `emit_flags` ثبات‌های `T0/T1` را خراب می‌کند، پس CF
باید **بعد** از آن محاسبه شود (نه قبل). برای عرض‌های زیر ۶۴ بیت، شیفتِ عریضِ
۶۴ بیتیِ همان عملوند بیتِ خارج‌شده را در اختیار می‌گذارد و برای شمارندهٔ بزرگ‌تر
از عرض، صفر می‌دهد — که دقیقاً CFِ x86 است.

**نقشهٔ SSE:** ثبات‌های میزبان `v0=FA, v1=FB, v2=FR, v3=FT`؛ فایلِ XMMِ مهمان در
`ctx.xmm` (آفستِ ۲۵۶). چون helperهای حافظه `v0..v7` را خراب می‌کنند، ترتیب همیشه
«اول دسترسیِ حافظه، بعد بارگذاریِ FP» است. عملیاتِ اسکالر نتیجه را در `FT`
می‌سازند و با `INS Vd.S/D[0]` در `FR`ِ کامل درج می‌کنند، چون FPِ اسکالرِ ARM
لین‌های بالای ثباتِ V را صفر می‌کند ولی x86 آن‌ها را نگه می‌دارد.

**`xscratch` در آفستِ ۵۱۲:** `load128/store128` یک اشاره‌گرِ **میزبان** می‌گیرند،
پس برای عملوندِ ۱۲۸ بیتیِ حافظه‌ای، مقصد مستقیماً `&ctx.xmm[i]` است. برای منبعِ
حافظه‌ایِ منطق/حسابِ بسته‌ای اما نمی‌توان از یک XMMِ مهمان به‌عنوان scratch استفاده
کرد؛ اسلاتِ `xscratch` برای همین اضافه شد (همهٔ آفست‌های قبلی دست‌نخورده ماندند).

**پرچمِ UCOMI/COMI:** پس از `FCMP`، x86 می‌خواهد `ZF=equal`, `PF=unordered`,
`CF=less`, `OF=SF=AF=0`. نگاشت: `CF = MI | VS`، `ZF = EQ`، `PF = VS`. چون
`bic_imm` از `T2` به‌عنوان scratchِ ماسک استفاده می‌کند، پاک‌سازیِ پرچم‌ها
**قبل** از ساختنِ مقدار انجام می‌شود.

**دو تفاوتِ واقعیِ ARM64:** (۱) `INS` برای لینِ ۳۲ بیتی `imm5=4` می‌خواهد؛ `imm5=1`
یعنی بایت. (۲) `FSQRT` برای عملوندِ منفی +NaN می‌دهد ولی x86 −NaN؛ بیتِ علامتِ منبع
به نتیجه OR می‌شود (اسکالر: `LSR`/`LSL`؛ بسته‌ای: `DUP`ِ ماسک + `AND` + `ORR`).
هر دو فقط با اجرای بایت‌ها روی **Unicorn/QEMU** آشکار شدند، نه با a64emu.

**مارشالینگِ مشترک:** `ctx_load`/`ctx_store` تنها راهِ انتقال وضعیت بین `Cpu` و
`JitCtx` هستند و هر دو مسیرِ `run_a64_native` و `run_a64_emu` از آن‌ها استفاده
می‌کنند. پیش از این، مسیرِ بومی `xmm` را کپی نمی‌کرد و همهٔ SSE روی صفر حساب
می‌شد — باگی که فقط بنچمارکِ بومیِ ARM64 نشانش داد.

**اثبات:** ۳۰۱ تست سبز؛ ۲۰/۲۰ بلوک روی Unicorn/QEMU؛ ۱۹/۱۹ برنامهٔ
بومیِ ARM64 یکسان با مفسر x86 (شامل ۵ برنامهٔ SSE). **صداقت:** پوششِ SSE یک هسته
است — `MIN/MAX` (تفاوتِ NaN/±۰)، `CVTxx2SI` با گرد کردنِ غیرِ truncate،
shuffle/unpack، `PCMPEQ*`، `PSHUFD` و SSE3/SSSE3/SSE4 هنوز مفسری‌اند؛ x87 و
رشته‌ها هم همین‌طور.


### DXGI + D3D11 + DXBC و Vulkan + SPIR-V — مرحلهٔ ۱۷ (v0.23)

**چرا یک لایه، نه دو:** هر دو API روی **همان** رسترizerِ نرم‌افزاری و همان
فریم‌بافرِ `Gfx` می‌نشینند که D3D7/D3D9 از آن استفاده می‌کنند. هیچ GPUِ میزبان،
هیچ Vulkanِ میزبان و هیچ وابستگیِ تازه‌ای در کار نیست؛ سطحِ نرم‌افزاریِ موجود
فقط یک front-endِ مدرن گرفت.

**فضاهای COM:** هر خانوادهٔ COM یک بازهٔ thunkِ جدا دارد تا شمارهٔ متدها
برخور نکند: DDraw در ۲۰۰، D3D9 در ۳۰۰۰، صدا در ۵۰۰۰، ورودی در ۶۰۰،
WASAPI در ۶۴۰۰، **DXGI در ۷۲۰۰ (گام ۱۰۰)**، **D3D11 در ۸۰۰۰ (گام ۲۰۰)** و
**blob در ۸۶۰۰**. ترتیب و تعدادِ آرگومانِ هر متد از **`d3d11.idl`/`dxgi.idl`ِ
Wine** گرفته شد (نه حدس): `ID3D11Device` ۴۳ متد، `ID3D11DeviceContext` ۱۱۵ متد،
`IDXGIOutput1` ۲۳ و `IDXGISwapChain1` ۲۹. جدولِ `com11_nargs`/`comx_nargs` همان
چیزی است که پاک‌سازیِ پشتهٔ stdcall را در x86 درست نگه می‌دارد.

**درسِ ABI که این مرحله آموخت:** توابعِ **صادراتیِ ساده** (`D3D11CreateDevice*`,
`CreateDXGIFactory*`, `D3DCompile`, همهٔ `vk*`) `this` ندارند، پس پارامترِ `n`
دقیقاً آرگومانِ `n` است؛ ولی **متدهای COM** یک `this` جلوتر دارند. یک تابعِ
`arg`ِ مشترک با انحرافِ ۱ برای هر دو، swapchain را در خانهٔ device می‌نوشت و
مهمان به آدرسِ صفر می‌پرید. حالا `pa()` (صادراتی) و `ca()` (COM) جدا هستند.
همین انحراف در **پاک‌سازیِ پشتهٔ stdcall** هم تکرار شده بود: `vulkan::nargs`
یک `1 +` اضافه داشت، پس هر `vk*` در x86 یک dwordِ زیادی pop می‌کرد. دو تستِ
نگهبان (`vulkan_stdcall_cleanup_matches_signature` برای هر ۹۱ export و
`d3d11_arg_counts_exports_vs_com`) این کلاس از باگ را می‌بندند.

**DXBC (`src/dxbc.rs`):** تجزیهٔ کانتینرِ DXBC (چهارCCهای ISGN/OSGN/SHDR/SHEX/
RDEF/STAT)، سپس رمزگشاییِ توکن‌های SM4/SM5: شمارهٔ opcode در ۱۱ بیتِ پایین،
طولِ دستور در ۸ بیتِ بالا، و برای هر عملوند یک توکنِ ۳۲ بیتی با
comps/swizzle/mask/file/index-representation. جدولِ ۲۸۶ opcode از
**`dxbc_bytecode.h`ِ RenderDoc** استخراج شد. ماشینِ مجازی چهار-لینِ `u32` است
(بیت‌های float دست‌نخورده می‌مانند) و مقصد همیشه عملوندِ **صفر** است.
`link()` پرش‌های `if/else/endif/loop` را به اندیسِ دستور حل می‌کند.

**درسِ هندل در برابر آدرس:** اسلات‌های `VSSetConstantBuffers` یک
**هندلِ `ID3D11Buffer`** نگه می‌دارند، نه آدرسِ داده. پاس دادنِ همان هندل به
ماشینِ مجازی باعث می‌شد شیدر به‌جای داده، **vtable** را بخواند؛ موقعیتِ رأس
صفر می‌شد و مثلث پیش از رسترization حذف می‌شد. حالا `draw()` هر هندل را از
`buffers11` به `addr` ترجمه می‌کند.

**درسِ winding:** مثلثِ (-۰٫۸,-۰٫۸) → (۰٫۸,-۰٫۸) → (۰,۰٫۸) در NDCِ D3D
پادساعت‌گرد است و با حالتِ پیش‌فرضِ rasterizer (`FrontCounterClockwise=FALSE`,
`CullMode=BACK`) **باید** حذف شود. رسترizer درست بود؛ دموی نمونه غلط بود و
ترتیبِ رأس‌ها اصلاح شد. همین اختلاف در Vulkan برعکس است چون +Y آن به پایین است.

**SPIR-V (`src/spirv.rs` + `src/spirv_opcodes.rs`):** ۱۲۹ ثابتِ opcode از
**گرامرِ رسمیِ `SPIRV-Headers`** تولید شد. تجزیه دو-گذره است چون طولِ آرایه
می‌تواند به ثابتی اشاره کند که **بعد** از `OpTypeArray` تعریف می‌شود. هر
`OpVariable`ِ سراسری باید به‌صورت **اشاره‌گر** در جدولِ مقدارها بنشیند
(`Val{ty, w: vec![id, 0]}`) وگرنه `OpLoad`/`OpAccessChain` صفر می‌خوانند.
`SpvVm` با `budget_hit` و `dropped_writes` حلقه‌های بی‌پایان و نوشتن‌های
نامعتبر را به‌جای hang، صادقانه گزارش می‌کند.

**Vulkan (`src/vulkan.rs`):** ۹۱ export با شمارهٔ thunkِ ۵۰۰..۵۹۰. برخلاف COM،
هندل‌ها اشاره‌گرِ مهمان‌اند و در `cpu.vk.objs` زندگی می‌کنند. command bufferها
**ضبط** می‌شوند (`VkCmd`) و در `vkQueueSubmit` **بازپخش** می‌شوند — همان مدلِ
یک درایورِ واقعی. `vkBindImageMemory` تصویر را روی حافظهٔ دستگاه alias می‌کند
تا نوشتن از هر دو طرف دیده شود. `vkQueuePresentKHR` سطحِ تصویر را در
`gfx.surfaces` ثبت و به `present_surface` می‌دهد تا نمایشگرِ زنده همان را blit کند.

**d3dcompiler (`src/d3dcompiler.rs`):** `CreateBlob`/`GetBlobPart`/`StripShader`
روی کانتینرِ DXBC واقعی کار می‌کنند و سرایند (تعدادِ chunk، آفست‌ها، اندازهٔ کل)
را بازنویسی می‌کنند. `D3DCompile`/`D3DPreprocess`/`D3DReflect`/`D3DDisassemble`
**`E_NOTIMPL`** برمی‌گردانند و یک هشدارِ `log_unimplemented` ثبت می‌کنند؛ هیچ
ادعای دروغینی در کار نیست.

**Compute (مرحلهٔ ۱۸ / v0.24):** همان ماشین‌های DXBC و SPIR-V حالا
entry pointِ compute را هم اجرا می‌کنند. در DXBC، `Stage::Compute`
(program-type `0x4353`)، اندازهٔ گروه (`dcl_thread_group`)، UAVهای
typed/raw/structured، حافظهٔ مشترکِ گروه (TGSM) و opcodeهای ۱۶۳..۱۹۰
(ld/store، هر ۲۱ فرمِ atomic، append/consume، sync) پیاده شده‌اند؛
شناسه‌های thread/group از امضای ورودی (`SV_DispatchThreadID` و غیره) می‌آیند.
در SPIR-V، `LocalSize`، BuiltInهای compute، نوشتن روی storage buffer و
atomicهای صحیح (`OpAtomicIAdd` و غیره، با شمارهٔ opcode از SPIRV-Headersِ
رسمیِ Khronos) اضافه شد. **مدلِ اجرا ترتیبی است**: هر invocation تا انتها
می‌رود و نوشتن‌های بافری‌اش پیش از invocationِ بعدی در حافظهٔ مهمان flush
می‌شود؛ به همین دلیل atomic و TGSM بدون زمان‌بندِ barrier واقعی coherent
می‌مانند و `sync`/`OpControlBarrier` یک no-op هستند. دسترسیِ خارج از
محدودهٔ UAV آدرسِ ۰ می‌دهد (خواندن ۰، نوشتن drop) — قاعدهٔ D3D11. لایهٔ
D3D11 متدهای `CreateComputeShader`/`CreateUnorderedAccessView`/`CSSet*`/
`Dispatch`/`DispatchIndirect`/`ClearUnorderedAccessView*`/`CopyStructureCount`
را با شمارندهٔ پنهانِ append/consume دارد و Vulkan سه exportِ
`vkCreateComputePipelines`/`vkCmdDispatch`/`vkCmdDispatchIndirect` (۹۴ export).
پایهٔ COMِ blobِ d3dcompiler از ۸۶۰۰ به **۱۱۴۰۰** منتقل شد چون دامنهٔ
۱۷-kindِ D3D11 (۸۰۰..۱۱۴۰۰) روی آن افتاده بود و هر فراخوانیِ `ID3D11Blob`
را به متدِ بافت هدایت می‌کرد؛ شرطِ routing حالا از `K_COUNT*COM11_STRIDE`
مشتق می‌شود.

**اثبات:** ۳۵۵ تست سبز (۲۹۶ واحد + ۴۱ integration + ۱۸ selftest).
تست‌های integrationِ مرحلهٔ ۱۷: رندرِ گرادیانیِ دموی D3D11 از IAT/COM (بیش از ۵۰۰
رنگِ متمایز = شیدرِ رأس و پیکسل واقعاً اجرا شدند)، هم‌ارزیِ JIT/مفسر روی همان
دمو، چرخشِ back bufferِ DXGI، round-tripِ blob/part/strip، و یک زنجیرهٔ کاملِ
Vulkan از `vkCreateInstance` تا `vkQueuePresentKHR` که **از روی ABIِ واقعیِ
x64** (RCX/RDX/R8/R9 + پشتهٔ سایه) صدا زده می‌شود و پیکسل‌های مثلث را می‌سنجد.
سه تستِ integrationِ مرحلهٔ ۱۸: dispatchِ computeِ D3D11 از ABIِ COM
(structured UAV، شمارندهٔ append/consume، CopyStructureCount، ClearUAVUint) و
دو مسیرِ computeِ Vulkan (مستقیم و `DispatchIndirect`) که نوشتنِ storage
buffer و atomicِ شمارنده را می‌سنجند.
تصویرِ قابل‌راستی‌آزمایی: `examples/d3d11demo_frame.png`.

**صداقت:** این یک پیاده‌سازیِ **نرم‌افزاریِ مسیرِ گرافیکی و compute** است، نه یک
درایورِ کاملِ D3D11/Vulkan. compute و UAV و atomic ✅ (مرحلهٔ ۱۸)؛ اما
geometry/hull/domain، MSAA، multi-RT، derivativeها، secondary command buffer،
sparse/timeline semaphore، SPIR-Vِ ۶۴/۱۶ بیتی و subgroup هنوز پیاده نشده‌اند؛
کامپایلِ HLSL و شیدرهای SM2/SM3 هم همین‌طور. مدلِ اجرای compute ترتیبی است
(نه موازیِ واقعی)، پس raceهای برنامه‌نویسی‌شده و divergent-barrier را مدل
نمی‌کند. هرچه پیاده نشده، صریحاً `E_NOTIMPL` یا
`VK_ERROR_FEATURE_NOT_PRESENT` برمی‌گرداند.

### پوستهٔ دسکتاپ شبیه ویندوز ۱۱ (`src/desktop.rs`) — مرحلهٔ ۱۹ (v0.25)

این یک **shellِ سمتِ میزبان** است، نه یک PE مهمان: مستقیم در `DisplayShared`
رندر می‌شود تا تجربهٔ کاربریِ شبیه ویندوز ۱۱ را بدون GPU میزبان نشان دهد.

- **رسترizerِ نرم‌افزاری (`Canvas`)**: بافرِ `0xAARRGGBB` با blendِ آلفا،
  مستطیلِ گردِ anti-aliased بر پایهٔ signed-distance field، outlineِ گرد،
  گرادیانِ عمودی، دایره/بیضی، خط، سایه و متنِ bitmapِ ۸×۸ (فونتِ public-domainِ
  font8x8 در `src/desktop_font.rs`). `to_rgba(brightness, night)` روشنایی و
  Night light را روی کلِ فریم اعمال می‌کند، پس این تنظیمات **واقعاً پیکسل‌ها را
  تغییر می‌دهند** و در تست اندازه‌گیری می‌شوند.
- **مدلِ پنجره (`Desktop`/`Win`/`App`/`Act`/`Hit`)**: قابِ گرد، سایه، title bar و
  دکمه‌های min/max/close؛ drag با ماوس، maximize، minimize، focus و z-order.
  hit-test از روی مستطیل‌های `Hit` که هر فریم هنگام رندر ساخته می‌شوند.
- **File Explorer**: ناوبریِ سریع، breadcrumb، نوارِ فرمان، نمای جزئیات
  Name/Date modified/Type/Size، انتخابِ ردیف و double-click برای ورود به پوشه،
  نوارِ وضعیت. فایل‌سیستمِ مجازی (`list_dir`) درایوها و پوشه‌های کاربر را می‌دهد.
- **Settings**: ناوبریِ کناری؛ System > Display با اسلایدرِ روشنایی، تاگلِ
  Night light و dropdownهای Scale/Resolution/Orientation؛ Personalization با
  کارتِ تمِ روشن/تاریک و پالتِ رنگِ accent. بقیهٔ صفحه‌ها placeholderِ صادقانه‌اند.
- **Start/taskbar**: منوی Start با جست‌وجو، شبکهٔ Pinned و Recommended و دکمهٔ
  power؛ taskbarِ مرکزی با آیکونِ برنامه‌ها، نشانگرِ اجرا، ساعت/تاریخ و تریِ
  شبکه/صدا/باتری. Notepad (با تایپِ زندهٔ کیبورد) و About هم هست.
- **حلقهٔ زنده (`run`)**: ورودیِ مرورگر هر tick پردازش می‌شود تا کلیکِ سریع از
  دست نرود؛ رندر throttle و wallpaperِ ثابت cache می‌شود. فرمانِ
  `simorgh desktop [--port N] [--width W] [--height H]` آن را سرو می‌کند.

**اثبات:** ۸ تستِ واحد (رسترizer، wallpaper/taskbar، ناوبریِ Explorer، کنترلِ
پنجره/drag، روشنایی/Night light/تمِ واقعی، فایل‌سیستم، ساعت، منوی Start) و ۳ تستِ
integration (encodeِ PNGِ فریم، تغییرِ واقعیِ پیکسل با روشنایی/Night light/تم،
جریانِ Explorer/Start). تصویرهای قابل‌راستی‌آزمایی: `examples/desktop_frame.png`
(Explorer)، `examples/desktop_settings.png` (Display) و `examples/desktop_dark.png`
(تمِ تاریک).

**صداقت:** این پوسته سمتِ میزبان است و کنترل‌های commonِ مهمان (`comctl32`) هنوز
پیاده نشده‌اند؛ فایل‌سیستمِ مجازی است (نه فایل‌سیستمِ واقعیِ مهمان)، و برنامه‌های
Edge/Store/Photos/Calc placeholderِ صادقانه‌اند.
