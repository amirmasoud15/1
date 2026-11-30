# تحقیق: اجرای برنامه‌های ویندوز روی لینوکس ARM64
## و نقشه راه ساخت یک سیستم‌عامل نیتیو لینوکسی با «Wine به‌عنوان دسکتاپ + FEX/Box64 به‌عنوان موتور اجرا»

**تاریخ تحقیق:** ۳۰ نوامبر ۲۰۲۶  
**دامنه:** اجرای برنامه‌های Windows (x86 32-bit و x86-64) روی لینوکس ARM64 (AArch64)، وضعیت اکوسیستم، و لیست کارهای لازم برای ساخت یک توزیع اختصاصی  
**مخاطب:** ایده‌پرداز پروژه — کسی که می‌خواهد Wine نقش دسکتاپ/شل را بازی کند و Box64 یا FEXCore «هسته» اجرای برنامه‌ها باشد

---

## ۰. خلاصه اجرایی (TL;DR)

1. **ایده شما از نظر مفهومی درست است، ولی یک اصلاح مهم دارد:** Box64 و FEX/FEXCore «کرنل» نیستند؛ هر دو **مترجم باینری در فضای کاربر (userspace)** هستند. کرنل سیستم شما همچنان **لینوکس** می‌ماند. معماری درست این است:
   - **کرنل:** Linux (با NTSYNC، binfmt_misc، صفحه حافظه 4K)
   - **«هسته ویندوزی» (شخصیت NT):** Wine — API ویندوز را پیاده‌سازی می‌کند
   - **موتور ترجمه CPU:** FEX (برای x86-64) و Box64/WowBox64 (برای x86 32-bit) — به‌صورت DLL **داخل** Wine بارگذاری می‌شوند
   - **دسکتاپ/شل:** `wine explorer /desktop=shell` روی یک کامپوزیتور Wayland مثل gamescope
2. **این دقیقاً معماری‌ای است که همین حالا محصولی شده** — لازم نیست از صفر اختراع کنید:
   - **Hangover** = Wine + FEX/Box64 دقیقاً به همین شکل (آخرین نسخه: hangover-11.16، اوت ۲۰۲۶) [1](https://github.com/AndreRH/hangover)
   - **Valve Proton 11 ARM + SteamOS روی Steam Frame** = همین پشته در یک محصول تجاری (هدست ARM64 با Snapdragon 8 Gen 3) [2](https://www.xda-developers.com/valve-isnt-ditching-windows-x86-quietly-making-optional/) [3](https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm)
   - **CrossOver Linux ARM64** = نسخه تجاری CodeWeavers بر پایه همین ایده [4](https://www.phoronix.com/linux/WINE)
3. **کار شما در واقع «بسته‌بندی و یکپارچه‌سازی» است، نه اختراع:** یک توزیع مینیمال ARM64 که مستقیم به یک session ویندوزی بوت می‌شود، با مدیریت برنامه/prefix، لانچر، و به‌روزرسانی.
4. **بزرگ‌ترین ریسک‌ها:** درایور GPU (نیاز به Vulkan 1.3)، صفحه حافظه 4K در برابر 16K، آنتی‌چیت سطح کرنل (غیرقابل اجرا)، عملکرد AVX، و هزینه نگهداری بلندمدت.

---

## ۱. مدل ذهنی درست: چه چیزی «هسته» است و چه چیزی نیست؟

### ۱.۱. سه مشکل جداگانه

اجرای یک برنامه ویندوزی روی سخت‌افزار ARM64 لینوکسی سه شکاف مستقل دارد:

| شکاف | راه‌حل | پروژه |
|---|---|---|
| **دستورالعمل CPU** (کد x86/x64 روی پردازنده ARM) | ترجمه باینری پویا (JIT/Dynarec) | FEX-Emu (FEXCore)، Box64، QEMU-user |
| **سیستم‌عامل / API** (فراخوانی‌های Win32/NT به‌جای POSIX) | بازپیاده‌سازی API ویندوز | Wine (ntdll, kernel32, user32, ...) |
| **گرافیک** (Direct3D به‌جای Vulkan/OpenGL) | ترجمه API گرافیکی | DXVK (D3D8–11→Vulkan)، VKD3D-Proton (D12→Vulkan)، WineD3D (→OpenGL) |

هیچ‌کدام از این‌ها کرنل نیستند. کرنل لینوکس همچنان مدیریت حافظه، زمان‌بندی، درایورها و syscallها را انجام می‌دهد. FEX و Box64 صرفاً یک پروسه userspace هستند که کد x86 را به ARM64 ترجمه می‌کنند — دقیقاً مثل کاری که Rosetta 2 اپل یا Prism مایکروسافت در سطح userspace انجام می‌دهند [2](https://www.xda-developers.com/valve-isnt-ditching-windows-x86-quietly-making-optional/).

### ۱.۲. نکته کلیدی: Wine خودش «رابط DLL امولاتور» دارد

از Wine 10.0 به بعد، Wine روی ARM64 دقیقاً مثل **Windows on ARM** طراحی شده است: کد داخلی Wine نیتیو ARM64 اجرا می‌شود و فقط کد اپلیکیشن x86 شبیه‌سازی می‌شود. Wine حتی همان نام‌های DLL مایکروسافت را تقلید می‌کند (`xtajit64.dll` یک stub در Wine است) و امولاتور از طریق رجیستری `HKLM\Software\Microsoft\Wow64\amd64` انتخاب می‌شود [5](https://www.heise.de/en/news/Wine-10-0-activates-Wayland-support-and-brings-a-new-multimedia-backend-10252014.html). یعنی:

> **ایده «Wine بشه دسکتاپ، Box64/FEXCore بشه هسته» عملاً همان معماری Windows-on-ARM است که روی کرنل لینوکس بازسازی شده — و اسمش Hangover است.**

مقایسه مستقیم:

| لایه | Windows on ARM (مایکروسافت) | سیستم‌عامل پیشنهادی شما |
|---|---|---|
| کرنل | NT kernel | **Linux kernel** (+ NTSYNC, binfmt_misc, SUD) |
| لایه سازگاری WoW64 | wow64win / wow64cpu | **Wine** (ntdll + win32u + WoW64 جدید) |
| JIT مترجم x64 | xtajit64.dll / Prism | **libarm64ecfex.dll (FEX)** یا Box64EC (در حال توسعه) |
| JIT مترجم x86 32-bit | xtajit.dll | **wowbox64.dll (Box64)** یا libwow64fex.dll |
| ABI ترکیبی | ARM64EC / ARM64X | **همان ARM64EC** (پشتیبانی رسمی Wine 10+) |
| Direct3D | D3D نیتیو | **DXVK / VKD3D-Proton** (نسخه‌های ARM64EC) |
| درایور GPU | درایور ویندوز | **Mesa** (RADV / Turnip / Asahi / ...) |

### ۱.۳. چرا «فقط کد اپلیکیشن» شبیه‌سازی می‌شود؟ (راز عملکرد Hangover)

روش سنتی (کند): کل Wine را زیر Box64 اجرا کنید → همه‌چیز، حتی syscallهای لینوکسی، شبیه‌سازی می‌شود.

روش Hangover (سریع): امولاتور به‌صورت یک DLL داخل Wine بارگذاری می‌شود و **فقط کد اپلیکیشن** را ترجمه می‌کند. به محض اینکه اپلیکیشن یک فراخوانی سیستمی ویندوزی/یونیکسی انجام دهد (مثلاً `NtUserCreateWindowEx`)، اجرا از امولاتور خارج شده و **نیتیو** ادامه می‌یابد. هیچ بخش یونیکسی اصلاً شبیه‌سازی نمی‌شود. این به لطف WoW64 جدید Wine و ABI ARM64EC ممکن شده و بنچمارک‌های خود پروژه برتری محسوس آن را نسبت به «Wine زیر Box64» نشان می‌دهد [1](https://github.com/AndreRH/hangover) [6](https://en.ubunlog.com/meet-hangover-wine-to-run-windows-apps-on-arm64/).

```
┌────────────────────────────────────────────────────────────────┐
│  برنامه ویندوزی (app.exe — کد x86 یا x64)                        │
│  ┌──────────────────────────┐                                  │
│  │ کد اپلیکیشن: داخل امولاتور │ ← FEX (x64) / Box64 (x86)        │
│  └───────────┬──────────────┘                                  │
│              │ فراخوانی Win32/NT → خروج از امولاتور (نیتیو)      │
│  ┌───────────▼──────────────────────────────────────────────┐  │
│  │ Wine (ARM64/ARM64EC نیتیو): ntdll, kernel32, user32, ... │  │
│  │ + DXVK/VKD3D (ARM64EC) + Wine Mono/Gecko                 │  │
│  └───────────┬──────────────────────────────────────────────┘  │
│              │ syscall لینوکس (نیتیو، سریع)                     │
│  ┌───────────▼──────────────┐   ┌───────────────────────────┐  │
│  │ کرنل Linux (ARM64)       │   │ Mesa / درایور GPU (نیتیو) │  │
│  │ NTSYNC, binfmt_misc, 4K  │   │ Vulkan 1.3                │  │
│  └──────────────────────────┘   └───────────────────────────┘  │
└────────────────────────────────────────────────────────────────┘
```

---

## ۲. وضعیت اکوسیستم (تا ۳۰ نوامبر ۲۰۲۶)

### ۲.۱. Wine — ستون فقرات «ویندوز روی لینوکس»

| نسخه | تاریخ | چه چیزی برای ARM64 آورد |
|---|---|---|
| **Wine 10.0** | ژانویه ۲۰۲۵ | پشتیبانی کامل **ARM64EC** و ماژول‌های ترکیبی ARM64X؛ رابط شبیه‌سازی x86-64 (فقط کد اپ شبیه‌سازی می‌شود)؛ درایور Wayland فعال پیش‌فرض؛ نیاز به صفحه 4K [7](https://www.ghacks.net/2025/01/23/wine-10-0-launches-with-enhanced-compatibility-for-windows-apps-on-linux/) [5](https://www.heise.de/en/news/Wine-10-0-activates-Wayland-support-and-brings-a-new-multimedia-backend-10252014.html) |
| **Wine 11.0** | ژانویه ۲۰۲۶ | تکمیل **WoW64 جدید** (اجرای برنامه‌های 32-bit و حتی 16-bit بدون کتابخانه‌های 32-bit یونیکس)؛ استفاده خودکار از **NTSYNC**؛ شبیه‌سازی صفحه 4K روی کرنل‌های 16K/64K (محدود — کرنل 4K اکیداً توصیه شده) [8](https://www.gamingonlinux.com/2026/01/windows-compatibility-layer-wine-11-arrives-bringing-masses-of-improvements-to-linux/) [9](https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html) |
| **Wine 11.5** | مارس ۲۰۲۶ | **Syscall User Dispatch** در NTDLL (ویژگی کرنل 5.11+) — رفع کرش برنامه‌هایی که مستقیماً دستور `SYSCALL` x86-64 می‌زنند (مثل RDR2 و Detroit)؛ استفاده از userfaultfd برای Write Watchها [10](https://www.phoronix.com/news/Wine-11.5-Released) |
| **Wine 11.16** | اوت ۲۰۲۶ | رمزگشایی سخت‌افزاری VA-API، بهبود ARM64 [4](https://www.phoronix.com/linux/WINE) |
| **Wine 11.22** | نوامبر ۲۰۲۶ | **پشتیبانی AVX در شبیه‌سازی x86 روی ARM64** — یکی از بزرگ‌ترین موانع اجرای بازی‌ها/برنامه‌های مدرن برداشته شد (البته AVX روی NEON 128-bit کند است)؛ ASLR [11](https://hwbusters.com/news/wine-11-22-brings-avx-to-x86-emulation-on-arm64-clearing-a-major-roadblock-for-windows-apps-on-arm/) |

- نسخه پایدار بعدی **Wine 12** اوایل ۲۰۲۷ منتشر می‌شود [11](https://hwbusters.com/news/wine-11-22-brings-avx-to-x86-emulation-on-arm64-clearing-a-major-roadblock-for-windows-apps-on-arm/).
- **دسکتاپ ویندوزی داخلی:** Wine یک شل دسکتاپ واقعی دارد: `wine explorer /desktop=shell,1920x1080` یک دسکتاپ مجازی با **تسک‌بار و منوی استارت** می‌سازد که حتی بدون برنامه باز، باز می‌ماند [12](https://forum.winehq.org/viewtopic.php?t=34886) [13](https://forum.winehq.org/viewtopic.php?t=37529). این همان «Wine به‌عنوان دسکتاپ» شماست.
- درایور Wayland Wine با رجیستری فعال می‌شود: `wine reg add HKCU\Software\Wine\Drivers /v Graphics /d wayland,x11` [1](https://github.com/AndreRH/hangover).

### ۲.۲. FEX-Emu / FEXCore — گزینه اول برای x86-64

- **چیست:** امولاتور userspace برای x86 و x86-64 روی ARM64 لینوکس با JIT؛ `FEXCore` کتابخانه هسته ترجمه آن است (پوشه FEXCore در مخزن). از thunking پشتیبانی می‌کند: فراخوانی‌های OpenGL/Vulkan از محیط x86 مستقیماً به کتابخانه‌های **نیتیو ARM64** هدایت می‌شوند (thunk libs) [14](https://github.com/FEX-Emu/FEX).
- **پشتیبانی Valve:** والو از ۲۰۱۸ اسپانسر FEX بوده؛ **FEX-2604** رسماً در **Proton 11.0 Beta** با پیکربندی ARM64EC ادغام شد؛ Proton 11 Beta 3 به **FEX-2605** ارتقا یافت (بهبود عملکرد 32/64-bit و کار روی Snapdragon X2 Elite) [2](https://www.xda-developers.com/valve-isnt-ditching-windows-x86-quietly-making-optional/) [15](https://www.gamingonlinux.com/2026/05/proton-11-0-1-beta-3-brings-fex-upgrades-for-linux-arm64-like-the-steam-frame/).
- **کش کد:** از سپتامبر ۲۰۲۶ کش دیسک (فرمت FOZ) دارد؛ والو آن را در Proton Experimental (ARM) فعال کرد تا stutter و 1%-low بهتر شود [16](https://www.digitalcitizen.life/proton-experimental-arm-fex-code-cache-steam-frame/).
- **RootFS:** برای اجرای باینری‌های لینوکسی x86 به یک RootFS x86-64 نیاز دارد (ابزار `FEXRootFSFetcher`؛ مثلاً Ubuntu 24.04 به‌صورت SquashFS) [14](https://github.com/FEX-Emu/FEX) [17](https://hub.docker.com/r/stevenlafl/fex).
- **binfmt_misc:** با ثبت FEX در binfmt_misc، باینری‌های x86 **شفاف** اجرا می‌شوند (`./app-x86` بدون هیچ پیشوندی) — جایگزین سریع‌تر qemu-user-static [18](https://github.com/PeronGH/FEX-static).
- **حداقل سخت‌افزار:** ARMv8.0-a با FEAT_FP و FEAT_CRC32؛ آخرین نسخه FEX-2611 (نوامبر ۲۰۲۶)؛ CI پروژه الان روی Snapdragon X2 Elite (ARMv9) اجرا می‌شود [14](https://github.com/FEX-Emu/FEX).
- **پیکربندی per-app:** سیستم AppConfig برای تنظیمات per-game (مثلاً خاموش‌کردن شبیه‌سازی TSO برای سرعت بیشتر) + رابط FEXConfig [14](https://github.com/FEX-Emu/FEX).

### ۲.۳. Box64 — گزینه جایگزین/مکمل

- **چیست:** امولاتور x86-64 userspace با Dynarec برای ARM64 (و RISC-V و LoongArch)؛ کتابخانه‌های نیتیو را برای برنامه‌های x86 «wrap» می‌کند. نسخه v0.4.2 (آوریل ۲۰۲۶): اورلی Vulkan (سازگاری با Steam لینوکس)، پشتیبانی SteamRT3/Proton 11، حالت AutoCRC (DIRTY=2)، بک‌اند جدید PPC64LE [19](https://box86.org/2026/04/new-box64-v0-4-2-released/) [20](https://github.com/ptitSeb/box64/releases).
- **WowBox64:** DLL امولاتور Box64 برای برنامه‌های **x86 32-bit** (`wowbox64.dll`) به **بالادست Wine راه یافته** (قبلاً box64cpu.dll در Hangover بود) — یعنی Wine رسمی حالا Box64 را به‌عنوان موتور i386 می‌شناسد [21](https://www.phoronix.com/news/Hangover-11.0-Released).
- **Box64EC:** نسخه‌ای از Box64 با ABI ARM64EC (برای اجرای x64 داخل Wine مثل FEX) **در حال توسعه است** — تا نوامبر ۲۰۲۶ emitterهای Dynarec کامپایل می‌شوند ولی JIT هنوز اجرا نمی‌شود [22](https://github.com/ptitSeb/box64/pull/4666). پس فعلاً برای x64، FEX انتخاب عملی است.
- **نقش در پشته شما:** Box64 امروز دو جا می‌درخشد: (۱) موتور پیش‌فرض x86 32-bit در Hangover/Wine، (۲) اجرای برنامه‌های لینوکسی x86-64 (مثل کلاینت Steam) به‌صورت مستقل.

### ۲.۴. Hangover — دقیقاً همان چیزی که می‌خواهید بسازید (به‌عنوان کتابخانه)

- پروژه André Zwing و Stefan Dösinger (شروع ۲۰۱۶): اجرای برنامه‌های Windows x86-64 و x86-32 روی Wineٔ ARM64. آخرین نسخه **hangover-11.16** (۳۰ اوت ۲۰۲۶) بر پایه Wine 11.16 + FEX 2608 + Box64 v0.4.4 [1](https://github.com/AndreRH/hangover).
- از Hangover 11.0 (ژانویه ۲۰۲۶): پشتیبانی QEMU حذف شد؛ فقط ~۱۰ پچ روی Wine بالادست باقی مانده (یعنی اکثر کار به بالادست منتقل شده)؛ بسته‌های آماده Debian 11/12/13 و Ubuntu 20.04/22.04/24.04/25.10 + بسته Termux [21](https://www.phoronix.com/news/Hangover-11.0-Released) [1](https://github.com/AndreRH/hangover).
- **انتخاب امولاتور با متغیر محیط:**
  - `HODLL64=libarm64ecfex.dll` → FEX برای x86-64 (پیش‌فرض)
  - `HODLL=wowbox64.dll` → Box64 برای x86 32-bit (پیش‌فرض)
  - `HODLL=libwow64fex.dll` → FEX برای x86 32-bit (جایگزین) [1](https://github.com/AndreRH/hangover)
- برنامه‌های ARM64 ویندوزی هم بدون شبیه‌سازی نیتیو اجرا می‌شوند (مثل 7-Zip ARM64) [1](https://github.com/AndreRH/hangover).
- شعبه RISC-V هم در حال توسعه است [1](https://github.com/AndreRH/hangover).
- **DXVK:** باینری‌های ARM64EC را در `system32` و x32 را در `syswow64` prefix کپی کنید؛ برای x64 اول ARM64EC را امتحان کنید (معمولاً سریع‌ترین)؛ نیاز به درایور **Vulkan 1.3** [1](https://github.com/AndreRH/hangover).

### ۲.۵. Proton 11 ARM + Steam Frame — اعتبارسنجی صنعتی ایده شما

- **Steam Frame** هدست واقعیت مجازی Valve با **Snapdragon 8 Gen 3 (ARM64) + 16GB LPDDR5X** است که **SteamOS 3 (لینوکس)** اجرا می‌کند [3](https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm) [23](https://www.itechguides.com/valve-steam-frame-explained-how-its-linux-vr-software-may-run-games/).
- مسیر اجرای بازی‌های ویندوزی x86: **Proton (Wine + DXVK + VKD3D-Proton) + FEX** — دقیقاً پشته‌ای که شما می‌خواهید [24](https://windowsforum.com/news/steam-frame-proton-fex-runs-windows-x86-lepton-runs-android.444728/) [2](https://www.xda-developers.com/valve-isnt-ditching-windows-x86-quietly-making-optional/).
- Valve صراحتاً می‌گوید Frame راه را برای **SteamOS عمومی روی ARM** باز می‌کند [25](https://www.technology.org/2026/09/17/valve-steamos-fex-lepton-compatibility-layers-steam-frame/).
- محدودیت رسمی: بازی‌های با **آنتی‌چیت سطح کرنل** (Valorant، Call of Duty، Battlefield 6، EA Sports) پشتیبانی نمی‌شوند [3](https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm).
- یک لایه دیگر به نام **Lepton** برای اجرای APKهای اندرویدی (ARM64) هم اضافه شده (بر پایه Waydroid/Anbox/Halium) — اگر بعداً خواستید برنامه‌های اندرویدی هم اجرا کنید، الگویش موجود است [24](https://windowsforum.com/news/steam-frame-proton-fex-runs-windows-x86-lepton-runs-android.444728/).

### ۲.۶. Fedora Asahi Remix + muvm — الگوی حل مشکل صفحه 16K

- روی Apple Silicon (صفحه 16K)، تیم Asahi یک **microVM با کرنل 4K** (ابزار `muvm`) اجرا می‌کند و FEX + Wine/Proton + DXVK/vkd3d داخل آن اجرا می‌شوند؛ درایورهای Vulkan 1.3 و OpenGL 4.6 منطبق (conformant) ساخته‌اند و بازی‌های AAA تجاری اجرا می‌شوند [26](https://fedoramagazine.org/gaming-on-fedora-asahi-remix/) [27](https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/).
- شعار پروژه: «اول صحت، بعد عملکرد» — انتظار واقع‌بینانه داشته باشید [27](https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/).
- اگر سخت‌افزار هدف شما صفحه 16K دارد (مثل Apple)، این الگو (muvm) یا شبیه‌سازی صفحه Wine 11 (محدود) دو گزینه‌اند؛ ساده‌ترین راه: **کرنل 4K از اول** [9](https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html).

### ۲.۷. اکوسیستم اندروید — اثبات اینکه پشته روی سخت‌افزار موبایل هم کار می‌کند

| پروژه | CPU | ویندوز | گرافیک |
|---|---|---|---|
| **Winlator** | Box86/Box64 | Wine | DXVK/VKD3D + Turnip (Adreno) / Zink / Vortek [28](https://hysenlabs.com/projects/brunodev85-winlator) |
| **GameNative** | FEX (پیش‌فرض از اواخر ۲۰۲۵) یا Box64 | Proton اندرویدی | DXVK/VKD3D + Turnip [29](https://umatechnology.org/pc-game-emulation-on-android-how-windows-games-run-and-which-gpus-work/) |
| **DroidDeck** | FEX | Proton ARM64 والو | DXVK + Turnip [29](https://umatechnology.org/pc-game-emulation-on-android-how-windows-games-run-and-which-gpus-work/) |

Winlator از یک کانتینر Ubuntu با PRoot استفاده می‌کند؛ درس مهم برای شما: **مدل «کانتینر/prefix به‌ازای هر برنامه»** و تنظیمات per-game (پریست Box64، رزولوشن، درایور) [30](https://winlatorapp.com/).

### ۲.۸. CrossOver (تجاری)

CodeWeavers از نوامبر ۲۰۲۵ **CrossOver Preview برای Linux ARM64** منتشر کرد (اجرای برنامه‌ها و بازی‌های x86/x64 ویندوز روی ARM64 لینوکس، حتی روی سرور Ampere) و در ژوئیه ۲۰۲۶ نسخه macOS را هم با Wine ARM64 + FEX آورد [4](https://www.phoronix.com/linux/WINE) [31](https://list.winehq.org/hyperkitty/list/wine-devel@list.winehq.org/thread/CKG5CEN2BE5VRXZ7O7NX4YUSBH3247WH/). یعنی این مسیر از نظر تجاری هم تأیید شده است.

---

## ۳. معماری پیشنهادی سیستم‌عامل شما («WineOS» — نام کاری)

### ۳.۱. نمودار کلی

```
┌─────────────────────────────────────────────────────────────────────┐
│                        سخت‌افزار ARM64                                │
│   Snapdragon X / X2 Elite · RK3588 · Apple Silicon · Ampere + GPU    │
└──────────────────────────────┬──────────────────────────────────────┘
┌──────────────────────────────▼──────────────────────────────────────┐
│  کرنل Linux ≥ 6.14 (ترجیحاً جدیدتر)                                  │
│  · CONFIG_ARM64_4K_PAGES=y                                           │
│  · NTSYNC (/dev/ntsync) · binfmt_misc · Syscall User Dispatch        │
│  · userfaultfd · KVM (اختیاری برای muvm) · DRM/KMS + درایور GPU      │
└──────────────────────────────┬──────────────────────────────────────┘
┌──────────────────────────────▼──────────────────────────────────────┐
│  Userland پایه (Buildroot / Yocto / Debian-minimal)                  │
│  systemd · PipeWire · libinput · NetworkManager · BlueZ · Mesa       │
└──────────────────────────────┬──────────────────────────────────────┘
┌──────────────────────────────▼──────────────────────────────────────┐
│  Session گرافیکی (systemd user service / autologin)                  │
│  ┌───────────────────────────────────────────────────────────────┐  │
│  │ کامپوزیتور Wayland: gamescope (گیمینگ) یا cage/labwc (kiosk)   │  │
│  │ + XWayland (fallback)                                          │  │
│  └───────────────────────────┬───────────────────────────────────┘  │
│  ┌───────────────────────────▼───────────────────────────────────┐  │
│  │ «دسکتاپ ویندوزی» = wine explorer /desktop=shell,RES           │  │
│  │ (تسک‌بار + منوی استارت Wine) یا لانچر اختصاصی شما             │  │
│  └───────────────────────────┬───────────────────────────────────┘  │
└──────────────────────────────┼──────────────────────────────────────┘
┌──────────────────────────────▼──────────────────────────────────────┐
│  لایه اجرای ویندوز (پشته Hangover/Proton-ARM)                        │
│  · Wine ARM64EC (ntdll/kernel32/user32 نیتیو)                       │
│  · x64 → libarm64ecfex.dll (FEX/FEXCore)                            │
│  · x86 32-bit → wowbox64.dll (Box64) یا libwow64fex.dll             │
│  · DXVK ARM64EC + VKD3D-Proton + WineD3D (fallback) + Zink          │
│  · Wine Mono / Wine Gecko / runtimeهای جایگزین                      │
│  · Prefix به‌ازای هر برنامه + AppConfig per-app (FEX/Box64)         │
└──────────────────────────────┬──────────────────────────────────────┘
┌──────────────────────────────▼──────────────────────────────────────┐
│  (اختیاری) برنامه‌های لینوکسی x86: FEX + RootFS + binfmt_misc        │
│  مثلاً کلاینت Steam لینوکس (x86-64) به‌صورت شفاف                    │
└─────────────────────────────────────────────────────────────────────┘
```

### ۳.۲. مشخصات هر لایه

**لایه ۱ — کرنل (الزامات دقیق):**

| مورد | چرا | منبع |
|---|---|---|
| Linux ≥ 6.14 | NTSYNC (همگام‌سازی NT در کرنل؛ Wine 11 خودکار استفاده می‌کند؛ `modprobe ntsync` → `/dev/ntsync`) | [32](https://fedoraproject.org/wiki/Changes/NTSYNC) [9](https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html) |
| `CONFIG_ARM64_4K_PAGES=y` | ABI ویندوز صفحه 4K می‌خواهد؛ Wine 11 شبیه‌سازی می‌کند ولی ناقص است و کرنل 4K اکیداً توصیه شده | [9](https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html) [8](https://www.gamingonlinux.com/2026/01/windows-compatibility-layer-wine-11-arrives-bringing-masses-of-improvements-to-linux/) |
| `CONFIG_BINFMT_MISC=y` | اجرای شفاف باینری‌های x86 لینوکسی با FEX/Box64 | [18](https://github.com/PeronGH/FEX-static) |
| Syscall User Dispatch (کرنل 5.11+) | Wine 11.5+ برای هندل‌کردن syscall مستقیم x86 | [10](https://www.phoronix.com/news/Wine-11.5-Released) |
| userfaultfd | Write Watchهای Wine 11.5+ | [33](https://www.techspot.com/downloads/4638-wine.html) |
| KVM (اختیاری) | فقط اگر استراتژی muvm برای صفحات 16K لازم شد (Apple) | [27](https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/) |
| DRM/KMS + Mesa جدید | گرافیک نیتیو؛ DXVK به Vulkan 1.3 نیاز دارد | [1](https://github.com/AndreRH/hangover) |

**لایه ۲ — پایه سیستم:** systemd (سرویس‌ها، session، لاگ)، PipeWire (صدا — Wine درایور PulseAudio/PipeWire دارد)، libinput/evdev (ورودی)، NetworkManager یا iwd (شبکه)، BlueZ (بلوتوث — Wine 10 درایور بلوتوث اولیه دارد [7](https://www.ghacks.net/2025/01/23/wine-10-0-launches-with-enhanced-compatibility-for-windows-apps-on-linux/))، Mesa (درایور GPU بسته به سخت‌افزار: RADV برای AMD، Turnip برای Adreno، Asahi برای Apple، NVK/NVIDIA برای انویدیا).

**لایه ۳ — session (الگوی SteamOS):** دقیقاً از معماری Game Mode استیم‌او‌اس کپی کنید: یک اسکریپت session که کامپوزیتور را با DRM/KMS اجرا می‌کند + برنامه شل را داخل آن + حلقه restart + محافظ boot-loop + دکمه «برگشت به دسکتاپ لینوکس» [34](https://github.com/downquark7/fedora-big-picture-gamemode) [35](https://github.com/kronflux/nixos-gaming). به‌جای `steam -gamepadui`، شل شما می‌شود:

```bash
gamescope -W 1920 -H 1080 -f -- wine explorer /desktop=shell,1920x1080
# یا برای حالت kiosk سبک:
cage -- wine explorer /desktop=shell,1920x1080
```

gamescope یک microcompositor والو است که هم nested و هم embedded اجرا می‌شود و برای گیمینگ ساخته شده (FSR، محدودیت FPS، spoof رزولوشن) [36](https://wiki.archlinux.org/title/Gamescope). Wine را می‌توانید با درایور Wayland (بومی) یا X11 (از طریق XWayland داخل gamescope) اجرا کنید [1](https://github.com/AndreRH/hangover).

**لایه ۴ — پشته اجرا:** Wine ARM64EC + FEX + WowBox64 + DXVK/VKD3D. دو راه:
- **راه سریع:** بسته‌های Hangover را مستقیم استفاده کنید (دی‌بیان/اوبونتو آماده دارد) [1](https://github.com/AndreRH/hangover).
- **راه بالادستی:** Wine رسمی + FEX PE (چون WowBox64 و رابط امولاتور دیگر بالادستی‌اند، فاصله Hangover با بالادست به ~۱۰ پچ رسیده) [21](https://www.phoronix.com/news/Hangover-11.0-Released).

**لایه ۵ — مدیریت برنامه:** prefix جدا per-app (الگوی Winlator)، نصب‌کننده/لانچر (می‌تواند خودش یک برنامه ویندوزی یا یک اپ نیتیو Qt/GTK باشد)، file association برای `.exe`/`.msi`، قالب‌های prefix با Mono/Gecko/DXVK از پیش نصب‌شده، انتخاب امولاتور per-app (`HODLL`/`HODLL64` و FEX AppConfig) [1](https://github.com/AndreRH/hangover) [14](https://github.com/FEX-Emu/FEX) [30](https://winlatorapp.com/).

---

## ۴. لیست کامل کارهای لازم (چک‌لیست اجرایی)

### فاز ۰ — نمونه اولیه (هفته ۱–۲): ثابت کنید روی سخت‌افزار شما کار می‌کند
- [ ] یک دستگاه ARM64 با کرنل ≥6.14 و صفحه 4K تهیه کنید (لیست سخت‌افزار در بخش ۶)
- [ ] Debian 13 / Ubuntu 24.04+ ARM64 نصب کنید
- [ ] بسته `hangover-11.16` را از GitHub Releases نصب کنید (`sudo apt install ./hangover*.deb`) [1](https://github.com/AndreRH/hangover)
- [ ] `modprobe ntsync` و بررسی `/dev/ntsync` [32](https://fedoraproject.org/wiki/Changes/NTSYNC)
- [ ] تست: `wine notepad` (x86 32-bit → WowBox64)، یک برنامه x64 مثل 7-Zip x64 (→ FEX)، 7-Zip ARM64 (نیتیو)
- [ ] DXVK ARM64EC را در prefix کپی کنید + override های `d3d9,d3d11,dxgi` در winecfg [1](https://github.com/AndreRH/hangover)
- [ ] تست گرافیک: یک بازی D3D9/D3D11 سبک؛ بررسی `vulkaninfo` (باید Vulkan 1.3 باشد)
- [ ] بنچمارک: مقایسه FEX در برابر WowBox64 برای برنامه‌های 32-bit؛ لاگ FPS

### فاز ۱ — «Wine دسکتاپ» (ماه ۱–۲): session اختصاصی روی دبیان
- [ ] نصب gamescope (یا cage/labwc) + XWayland
- [ ] فعال‌سازی درایور Wayland Wine: `wine reg add HKCU\Software\Wine\Drivers /v Graphics /d wayland,x11` [1](https://github.com/AndreRH/hangover)
- [ ] اسکریپت session: کامپوزیتور → `wine explorer /desktop=shell,RES` → حلقه restart با محافظ boot-loop (الگوی gamescope-session استیم‌او‌اس) [34](https://github.com/downquark7/fedora-big-picture-gamemode)
- [ ] systemd user service یا SDDM autologin برای بوت مستقیم به session
- [ ] یک session fallback لینوکسی (KDE/labwc) برای نجات و تنظیمات
- [ ] لانچر v0: نصب `.exe`/`.msi`، ساخت prefix per-app، لیست برنامه‌ها، اجرا با یک کلیک
- [ ] تنظیمات per-app: انتخاب امولاتور (HODLL/HODLL64)، رزولوشن، FEX AppConfig، پریست‌های Box64 [1](https://github.com/AndreRH/hangover) [14](https://github.com/FEX-Emu/FEX)
- [ ] (اختیاری) FEX + RootFS + binfmt_misc برای اجرای کلاینت Steam لینوکسی x86 [14](https://github.com/FEX-Emu/FEX) [18](https://github.com/PeronGH/FEX-static)
- [ ] صدا (PipeWire)، کیبورد/ماوس/گیم‌پد (libinput + Wine HID)، فونت‌ها (Liberation/DejaVu؛ corefonts فقط با اقدام کاربر)

### فاز ۲ — توزیع اختصاصی (ماه ۲–۴): ایمیج قابل فلش
- [ ] انتخاب سیستم ساخت: **Buildroot** (ساده، مینیمال، kiosk/appliance — بدون package manager در زمان اجرا) یا **Yocto** (لایه‌ای، تجاری، reproducible، مناسب محصول بلندمدت) [37](https://dev.to/clioxie121/choosing-the-best-linux-distribution-for-embedded-systems-5g01) [38](https://www.aestechno.com/en/embedded-linux-distributions-comparison/)
- [ ] تعریف machine/BSP برای سخت‌افزار هدف؛ کرنل با کانفیگ بخش ۳.۲
- [ ] recipe/package برای: Wine ARM64EC، FEX، Box64، DXVK ARM64EC، VKD3D-Proton، Mesa، gamescope، PipeWire، لانچر شما
- [ ] حذف هرچیز غیرضروری؛ بوت سریع (هدف: <۱۰ ثانیه تا دسکتاپ ویندوزی)
- [ ] سیستم به‌روزرسانی A/B: RAUC یا SWUpdate (الگوی Yocto/Buildroot) یا OSTree (الگوی SteamOS) [38](https://www.aestechno.com/en/embedded-linux-distributions-comparison/) [39](https://ftechizsolutions.com/services/embedded-linux/)
- [ ] ایمیج قابل فلش + CI برای ساخت reproducible

### فاز ۳ — محصول (ماه ۴–۶+): پایداری، امنیت، اکوسیستم
- [ ] sandbox برنامه‌ها (bubblewrap/Flatpak-style) — مخصوصاً چون JIT نیاز به execmem دارد
- [ ] ماتریس سازگاری: Notepad++، 7-Zip، Office، Photoshop (پچ‌های Photoshop 2021/2025 در Wine در حال ورود است [4](https://www.phoronix.com/linux/WINE))، بازی‌های شاخص
- [ ] گزارش‌گیری خودکار crash + ارسال لاگ (اختیاری، opt-in)
- [ ] به‌روزرسانی OTA امن (امضا شده) + rollback
- [ ] مستندات کاربر + «فروشگاه»/کاتالوگ برنامه‌های تست‌شده
- [ ] برندینگ و حقوقی (بخش ۵.۴)
- [ ] مانیتورینگ بالادست: Wine 12 (اوایل ۲۰۲۷)، Box64EC، FEX releases — پشته شما باید rebase منظم داشته باشد

---

## ۵. چالش‌ها، محدودیت‌ها و ریسک‌ها

### ۵.۱. فنی
| چالش | وضعیت | راهکار |
|---|---|---|
| **درایور GPU / Vulkan 1.3** | DXVK به Vulkan 1.3 با featureهای خاص نیاز دارد؛ روی خیلی از سخت‌افزارهای ARM64 موجود نیست [1](https://github.com/AndreRH/hangover) | سخت‌افزار با Mesa بالغ انتخاب کنید (AMD دسکرت، Adreno+Turnip، Apple+Asahi)؛ Mali/PanVK هنوز نابالغ |
| **صفحه حافظه 16K/64K** | ABI ویندوز 4K است؛ شبیه‌سازی Wine 11 ناقص است [9](https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html) | کرنل 4K؛ یا الگوی muvm (میکرو VM با کرنل 4K) روی Apple [27](https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/) |
| **AVX/AVX2** | تازه در Wine 11.22 اضافه شد؛ روی NEON 128-bit گران است [11](https://hwbusters.com/news/wine-11-22-brings-avx-to-x86-emulation-on-arm64-clearing-a-major-roadblock-for-windows-apps-on-arm/) | «اجرا می‌شود ولی کند» بهتر از «اصلاً اجرا نمی‌شود»؛ FEX هم AVX را ترجمه می‌کند؛ per-app tuning |
| **آنتی‌چیت سطح کرنل** | رسماً غیرقابل اجرا (Valorant، CoD، BF6، EA) [3](https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm) | خارج از دامنه؛ در کاتالوگ علامت بزنید |
| **DRM و لانچرهای خاص** | برخی برنامه‌های DRM-دار مشکل دارند [40](https://www.webpronews.com/hangover-10-14-boosts-windows-app-emulation-on-arm-linux-systems/) | تست موردی؛ SMC handling در FEX/Box64 بهبود یافته |
| **عملکرد** | سربار ترجمه وجود دارد؛ عدد جهانی قابل اتکا نیست؛ بنچمارک Hangover برتری «فقط اپ» را نشان می‌دهد [1](https://github.com/AndreRH/hangover) | کش کد FEX (FOZ) برای کاهش stutter [16](https://www.digitalcitizen.life/proton-experimental-arm-fex-code-cache-steam-frame/)؛ ARM64EC معمولاً سریع‌تر ولی همیشه نه — بنچمارک per-app لازم [41](https://github.com/codyavila/XIVLauncher-Odin-Releases/releases/tag/dxvk-comparison-2026-10-22) |
| **حافظه** | RootFS + JIT cache + خود برنامه؛ muvm تا ۸۰٪ RAM را پیش‌فرض می‌گیرد [27](https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/) | ۱۶GB+ برای گیمینگ؛ مدیریت prefix |
| **برنامه‌های 32-bit قدیمی** | WoW64 جدید Wine 11 حتی 16-bit را هم پوشش می‌دهد [8](https://www.gamingonlinux.com/2026/01/windows-compatibility-layer-wine-11-arrives-bringing-masses-of-improvements-to-linux/) | WowBox64 یا libwow64fex را per-app امتحان کنید |

### ۵.۲. نگهداری
- پشته شما ۶ پروژه بالادست فعال دارد (Wine, FEX, Box64, DXVK, VKD3D-Proton, Mesa) + پچ‌های Hangover. **بدون rebase منظم، ظرف چند ماه از رده خارج می‌شوید.** خبر خوب: Hangover به ~۱۰ پچ رسیده یعنی بار نگهداری کم شده [21](https://www.phoronix.com/news/Hangover-11.0-Released).
- توسعه‌دهنده اصلی Hangover اعلام کرده زمان کمتری می‌گذارد (به‌جز RISC-V) — روی کمک تجاری/جامعه حساب کنید [1](https://github.com/AndreRH/hangover).

### ۵.۳. امنیتی
- JIT یعنی حافظه W^X/execmem؛ sandbox (bubblewrap) و به‌روزرسانی منظم ضروری است.
- برنامه‌های ویندوزی ناشناخته = کد ناشناخته؛ همان ریسک اجرای کد دلخواه را دارند (FEX در userspace است، ریسک اضافی‌اش محدود است) [42](https://blog.www2.ro/fex-emulator-let-windows-games).
- binfmt_misc: پرچم credentials (C) در ثبت‌کننده‌ها پیامد امنیتی دارد (setuid) — در طراحی ایمیج به آن دقت کنید [43](https://github.com/aurora-silicon/debian-aurora/pull/15).

### ۵.۴. حقوقی/برندینگ
- Wine (LGPL-2.1)، FEX (MIT)، Box64 (MIT)، DXVK (zlib)، Mesa (MIT) — همه قابل توزیع آزاد.
- **DLLها و runtimeهای مایکروسافت را توزیع نکنید** (mfc/vcrun/.NET Framework/فونت‌های Segoe/Tahoma و ...). Wine Mono/Gecko جایگزین‌های آزادند؛ نصب‌کننده‌های کاربر باید خودشان EULA را بپذیرند. Winlator هم دقیقاً همین مدل را دارد: ابزار آزاد، برنامه‌ها را کاربر تأمین می‌کند [30](https://winlatorapp.com/).
- نام و ظاهر: از نام/برند «Windows» استفاده نکنید؛ دسکتاپ شبیه ویندوز از نظر UI مشکلی ندارد ولی ادعای «ویندوز» نکنید.

---

## ۶. سخت‌افزار هدف پیشنهادی

| سخت‌افزار | وضعیت برای این پروژه |
|---|---|
| **لپ‌تاپ‌های Snapdragon X Elite / X2 Elite** | بهترین گزینه لپ‌تاپی؛ کار روی پشتیبانی X2 Elite در FEX-2605 در جریان است و CI خود FEX حالا روی X2 Elite اجرا می‌شود [15](https://www.gamingonlinux.com/2026/05/proton-11-0-1-beta-3-brings-fex-upgrades-for-linux-arm64-like-the-steam-frame/) [14](https://github.com/FEX-Emu/FEX)؛ GPU Adreno با Turnip |
| **Apple Silicon (M1–M4) + Fedora Asahi** | بالغ‌ترین درایور GPU متن‌باز ARM (Vulkan 1.3 conformant)؛ نیاز به muvm/کرنل 4K [26](https://fedoramagazine.org/gaming-on-fedora-asahi-remix/) |
| **Ampere Altra/Altra Max + GPU دسکرت AMD** | الگوی سرور/ورک‌استیشن؛ CrossOver ARM64 روی System76 Thelio Astra (Ampere) تست شده [4](https://www.phoronix.com/linux/WINE)؛ RADV بالغ |
| **Steam Frame (Snapdragon 8 Gen 3)** | خود محصول Valve — می‌توانید SteamOS آن را مطالعه/الگو بگیرید [3](https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm) |
| **Raspberry Pi 5 / RK3588** | ارزان برای توسعه CPU؛ ولی GPU/Vulkan نابالغ برای DXVK — برای دموهای سبک خوب است، محصول نهایی نه [44](https://news.lavx.hu/article/hangover-11-0-release-unlocks-windows-x86-apps-on-arm64-linux) |

حداقل‌ها: ARMv8.0+ با FP و CRC32 (الزام FEX) [14](https://github.com/FEX-Emu/FEX)؛ برای تجربه خوب: ARMv8.2+ (LSE atomics به درد ترجمه x86 می‌خورد [41](https://github.com/codyavila/XIVLauncher-Odin-Releases/releases/tag/dxvk-comparison-2026-10-22))، ۱۶GB RAM، GPU با Vulkan 1.3.

---

## ۷. نسخه سریع PoC (روی یک دستگاه ARM64 موجود)

```bash
# ۱) پیش‌نیازها (Debian 13 / Ubuntu 24.04+ ARM64، کرنل ≥ 6.14)
uname -r                          # ≥ 6.14
sudo modprobe ntsync && ls /dev/ntsync
getconf PAGESIZE                  # باید 4096 باشد

# ۲) نصب Hangover (بسته آماده از GitHub Releases)
sudo apt install ./hangover_11.16-1_arm64.deb   # نام فایل بسته را با release تطبیق دهید

# ۳) تست‌های پایه
wine notepad                      # x86 32-bit → WowBox64 (پیش‌فرض)
wine 7z2409-x64.exe               # x64 → FEX (پیش‌فرض)
HODLL=libwow64fex.dll wine app32.exe   # x86 با FEX به‌جای Box64

# ۴) دسکتاپ ویندوزی به‌عنوان شل
sudo apt install gamescope
gamescope -W 1920 -H 1080 -f -- wine explorer /desktop=shell,1920x1080

# ۵) Wayland نیتیو Wine (اختیاری)
wine reg add 'HKCU\Software\Wine\Drivers' /v Graphics /d wayland,x11

# ۶) DXVK (باینری‌های ARM64EC از بسته Hangover)
cp dxvk/arm64ec/*.dll "$WINEPREFIX/drive_c/windows/system32/"
cp dxvk/x32/*.dll   "$WINEPREFIX/drive_c/windows/syswow64/"
# winecfg → Libraries → native overrides: d3d8, d3d9, d3d10core, d3d11, dxgi
```

منابع دستورات: README رسمی Hangover [1](https://github.com/AndreRH/hangover)، فروم WineHQ برای explorer desktop [12](https://forum.winehq.org/viewtopic.php?t=34886)، ArchWiki برای gamescope [36](https://wiki.archlinux.org/title/Gamescope).

---

## ۸. جمع‌بندی — پاسخ مستقیم به سؤال شما

**«چه کارهایی لازمه؟»** — به ترتیب اولویت:

1. **اصلاح معماری:** کرنل = لینوکس (با NTSYNC/binfmt/4K). «هسته ویندوزی» = Wine. «موتور ترجمه» = FEX (x64) + Box64 (x86). این سه‌گانه با هم = Hangover/Proton-ARM.
2. **چرخ را دوباره اختراع نکنید:** از بسته‌های Hangover یا Proton 11 ARM شروع کنید؛ فاصله‌شان با Wine بالادست کم است.
3. **دسکتاپ = gamescope/cage + `wine explorer /desktop=shell`** با session manager به سبک SteamOS (restart loop، fallback، autologin).
4. **توزیع = Buildroot (ساده) یا Yocto (محصولی)** با ایمیج A/B و OTA.
5. **ارزش افزوده شما** = لانچر/نصب‌کننده، مدیریت prefix per-app، تنظیمات per-app امولاتور، کاتالوگ سازگاری، و تجربه کاربری یکپارچه — نه خود امولاتور.
6. **ریسک‌ها را بپذیرید:** آنتی‌چیت کرنل نه؛ AVX کند؛ GPU باید Vulkan 1.3 داشته باشد؛ نگهداری مستمر لازم است.

---

## ۹. منابع

1. Hangover (مخزن رسمی): https://github.com/AndreRH/hangover
2. XDA — Valve/FEX/Proton ARM: https://www.xda-developers.com/valve-isnt-ditching-windows-x86-quietly-making-optional/
3. TechTimes — Steam Frame/FEX: https://www.techtimes.com/articles/320940/20260718/steamvr-dashboard-rebuilt-steam-deck-controls-frame-launch-nears.htm
4. Phoronix — آرشیو اخبار Wine (CrossOver ARM64، Hangover 11.0، Wine 11.16، Photoshop): https://www.phoronix.com/linux/WINE
5. heise — Wine 10.0 (ARM64EC، Wayland، صفحه 4K): https://www.heise.de/en/news/Wine-10-0-activates-Wayland-support-and-brings-a-new-multimedia-backend-10252014.html
6. Ubunlog — معرفی Hangover: https://en.ubunlog.com/meet-hangover-wine-to-run-windows-apps-on-arm64/
7. gHacks — Wine 10.0: https://www.ghacks.net/2025/01/23/wine-10-0-launches-with-enhanced-compatibility-for-windows-apps-on-linux/
8. GamingOnLinux — Wine 11.0: https://www.gamingonlinux.com/2026/01/windows-compatibility-layer-wine-11-arrives-bringing-masses-of-improvements-to-linux/
9. heise — Wine 11.0 (WoW64 کامل، NTSYNC، شبیه‌سازی 4K): https://www.heise.de/en/news/Wine-11-0-uncorks-New-WoW64-architecture-is-complete-11140791.html
10. Phoronix — Wine 11.5 (Syscall User Dispatch): https://www.phoronix.com/news/Wine-11.5-Released
11. HWBusters — Wine 11.22 (AVX روی ARM64): https://hwbusters.com/news/wine-11-22-brings-avx-to-x86-emulation-on-arm64-clearing-a-major-roadblock-for-windows-apps-on-arm/
12. WineHQ Forum — explorer desktop shell: https://forum.winehq.org/viewtopic.php?t=34886
13. WineHQ Forum — حالت دسکتاپ: https://forum.winehq.org/viewtopic.php?t=37529
14. FEX-Emu (مخزن رسمی): https://github.com/FEX-Emu/FEX
15. GamingOnLinux — Proton 11 Beta 3 / FEX-2605: https://www.gamingonlinux.com/2026/05/proton-11-0-1-beta-3-brings-fex-upgrades-for-linux-arm64-like-the-steam-frame/
16. DigitalCitizen — کش کد FEX در Proton ARM: https://www.digitalcitizen.life/proton-experimental-arm-fex-code-cache-steam-frame/
17. Docker stevenlafl/fex (RootFS/binfmt): https://hub.docker.com/r/stevenlafl/fex
18. FEX-static (binfmt_misc): https://github.com/PeronGH/FEX-static
19. box86.org — Box64 v0.4.2: https://box86.org/2026/04/new-box64-v0-4-2-released/
20. Box64 Releases: https://github.com/ptitSeb/box64/releases
21. Phoronix — Hangover 11.0 (WowBox64 بالادستی، حذف QEMU): https://www.phoronix.com/news/Hangover-11.0-Released
22. Box64 PR #4666 — Box64EC Dynarec: https://github.com/ptitSeb/box64/pull/4666
23. iTechGuides — Steam Frame: https://www.itechguides.com/valve-steam-frame-explained-how-its-linux-vr-software-may-run-games/
24. WindowsForum — Proton+FEX/Lepton: https://windowsforum.com/news/steam-frame-proton-fex-runs-windows-x86-lepton-runs-android.444728/
25. Technology.org — FEX/Lepton SteamOS: https://www.technology.org/2026/09/17/valve-steamos-fex-lepton-compatibility-layers-steam-frame/
26. Fedora Magazine — Gaming on Asahi (muvm): https://fedoramagazine.org/gaming-on-fedora-asahi-remix/
27. PC Gamer — Asahi/FEX/muvm: https://www.pcgamer.com/software/operating-systems/correctness-comes-first-performance-improves-next-fedora-asahi-remix-project-brings-windows-pc-gaming-to-apple-silicon-macs/
28. Winlator (تحلیل معماری): https://hysenlabs.com/projects/brunodev85-winlator
29. UMA Technology — مقایسه Winlator/GameNative/DroidDeck: https://umatechnology.org/pc-game-emulation-on-android-how-windows-games-run-and-which-gpus-work/
30. Winlator (نصب/تنظیمات/حقوقی): https://winlatorapp.com/
31. Wine-Devel — CrossOver Preview macOS ARM64+FEX: https://list.winehq.org/hyperkitty/list/wine-devel@list.winehq.org/thread/CKG5CEN2BE5VRXZ7O7NX4YUSBH3247WH/
32. Fedora Wiki — NTSYNC: https://fedoraproject.org/wiki/Changes/NTSYNC
33. TechSpot — Wine 11.5 changelog: https://www.techspot.com/downloads/4638-wine.html
34. fedora-big-picture-gamemode (معماری session): https://github.com/downquark7/fedora-big-picture-gamemode
35. nixos-gaming (session lifecycle): https://github.com/kronflux/nixos-gaming
36. ArchWiki — Gamescope: https://wiki.archlinux.org/title/Gamescope
37. DEV — انتخاب توزیع امبدد: https://dev.to/clioxie121/choosing-the-best-linux-distribution-for-embedded-systems-5g01
38. AESTECHNO — Buildroot/Yocto: https://www.aestechno.com/en/embedded-linux-distributions-comparison/
39. ftechiz — Yocto/RAUC/SWUpdate: https://ftechizsolutions.com/services/embedded-linux/
40. WebProNews — Hangover 10.14 (DRM/محدودیت‌ها): https://www.webpronews.com/hangover-10-14-boosts-windows-app-emulation-on-arm-linux-systems/
41. XIVLauncher-Odin — مقایسه DXVK ARM64EC/x64 (LSE atomics): https://github.com/codyavila/XIVLauncher-Odin-Releases/releases/tag/dxvk-comparison-2026-10-22
42. FEX on Apple Silicon (ریسک امنیتی userspace): https://blog.www2.ro/fex-emulator-let-windows-games
43. debian-aurora PR #15 — پرچم credentials در binfmt: https://github.com/aurora-silicon/debian-aurora/pull/15
44. lavx — Hangover 11.0 (محدودیت Pi5): https://news.lavx.hu/article/hangover-11-0-release-unlocks-windows-x86-apps-on-arm64-linux

> یادداشت روش‌شناسی: اعداد عملکردی غیررسمی (مثل «۶۰–۸۰٪ نیتیو») در برخی مقالات ثانویه دیده می‌شود ولی منبع اولیه قابل اتکایی ندارند؛ در این سند عمداً از ذکر آن‌ها خودداری شده و به‌جای آن به بنچمارک‌های رسمی Hangover و تجربه محصولی Valve ارجاع داده شده است.
