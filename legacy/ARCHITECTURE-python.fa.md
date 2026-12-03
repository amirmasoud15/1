# سیمرغ (Simorgh) — معماری، الگوها و چک‌لیست کامل نیازمندی‌ها

**نسخه:** 0.1.0 · **تاریخ:** ۳۰ نوامبر ۲۰۲۶  
**هدف:** یک سیستم واحد که روی **هر توزیع لینوکس** (x86_64 و ARM64) نصب شود و بازی‌های ویندوزی را **تمیز، سریع و قابل‌تنظیم** اجرا کند — با الهام از بهترین‌های اکوسیستم و ترکیب آن‌ها در یک تجربه یکپارچه.

---

## ۱. سیمرغ چیست و چه چیزی نیست

سیمرغ یک **مدیر runtime + لانچر + داشبورد** است، نه یک امولاتور جدید. موتورهای اجرا را از پروژه‌های بالغ می‌گیرد و آن‌ها را به‌صورت هوشمند، خودکار و per-game می‌چیند:

- روی **x86_64**: Proton-GE / Wine + DXVK + VKD3D-Proton + NTSYNC + GameMode + Gamescope
- روی **ARM64**: Hangover (Wine + FEX برای x64 + Box64 برای x86) + DXVK ARM64EC + تنظیمات per-game FEX/Box64
- هر بازی **prefix جداگانه** دارد (الگوی Winlator/Bottles) تا تنظیمات و DLLها قاطی نشوند
- یک **doctor** سیستم را بررسی می‌کند و دقیقاً می‌گوید چه چیزی کم است و چطور رفعش کنید
- یک **موتور پلن** قبل از اجرا، دستور + محیط + یادداشت‌ها را می‌سازد (dry-run) تا اجرا شفاف و قابل‌اشکال‌زدایی باشد

**چیزی که سیمرغ اختراع نمی‌کند:** کرنل، امولاتور CPU، مترجم گرافیک. این‌ها همان Linux + FEX/Box64 + DXVK/VKD3D هستند. ارزش سیمرغ در **یکپارچه‌سازی، تشخیص خودکار، تنظیم per-game و تجربه کاربری** است.

---

## ۲. از هر پروژه چه الگو گرفتیم

| پروژه مرجع | چه چیزی الگو شد | پیاده‌سازی در سیمرغ |
|---|---|---|
| **Proton / umu-launcher** | اجرای Proton خارج از Steam با Steam Runtime | `launch.py`: مسیر umu-run با `PROTONPATH/GAMEID/STORE`؛ fallback مستقیم `proton run` |
| **Hangover** | فقط کد اپ شبیه‌سازی شود، syscallها نیتیو؛ FEX برای x64، Box64 برای x86 | `runtimes.select` مسیر Hangover را روی ARM64 انتخاب می‌کند؛ `HODLL64/HODLL` + envهای FEX/Box64 |
| **Winlator / GameNative** | کانتینر/prefix per-game + پریست‌های per-game | `prefix.py` + `games.py`: هر بازی prefix و پروفایل جدا؛ انتخاب امولاتور per-game |
| **Bottles / Lutris** | کتابخانه بازی + مدیریت runner + نصب‌کننده | `games.py` (کتابخانه JSON) + `runtimes.py` (کشف/نصب/حذف) + CLI/UI |
| **SteamOS / gamescope-session** | session گیمینگ، GameMode، MangoHud، NTSYNC | `launch.py`: wrapperهای gamescope/gamemode، `MANGOHUD=1`، `PROTON_USE_NTSYNC=1` |
| **Heroic** | تجربه لانچر تمیز و یکپارچه | داشبورد وب دوزبانه (فا/EN) با کارت بازی، پلن اجرا، لاگ |
| **Fedora Asahi / muvm** | مشکل صفحه 16K و راه‌حل کرنل 4K | `sysinfo.doctor`: تشخیص صفحه 16K و توصیه کرنل 4K/muvm |
| **FEX-Emu** | thunking، کش کد، AppConfig per-app | envهای `FEX_VECTORTSOENABLED/FEX_MEMCPYSETTSOENABLED` per-profile؛ کش شیدر per-game |
| **Box64** | Dynarec + StrongMem + FastNan | envهای `BOX64_DYNAREC*` per-profile |

---

## ۳. معماری لایه‌ها

```
┌───────────────────────────────────────────────────────────────┐
│  کاربر: CLI (simorgh …)  یا  داشبورد وب (simorgh ui)           │
└──────────────────────────────┬────────────────────────────────┘
──────────────────────────────▼────────────────────────────────┐
│  simorgh.cli / simorgh.web.server  (رابط‌ها)                   │
└──────────────────────────────┬────────────────────────────────┘
┌──────────────────────────────▼────────────────────────────────┐
│  هسته (simorgh.core)                                           │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌──────────────────┐  │
│  │ sysinfo  │ │ games    │ │ runtimes │ │ launch (موتور پلن)│  │
│  │ + doctor │ │ کتابخانه │ │ کشف/نصب  │ │ + پروفایل‌ها      │  │
│  └────────── └──────────┘ ──────────┘ └──────────────────┘  │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐                       │
│  │ pe       │ │ prefix   │ │ config   │                       │
│  │ تشخیص exe│ │ per-game │ │ سراسری   │                       │
│  └────────── └────────── ──────────┘                       │
└──────────────────────────────┬────────────────────────────────┘
┌──────────────────────────────▼────────────────────────────────┐
│  اجراگرهای بیرونی (نصب/کشف می‌شوند، اختراع نمی‌شوند)            │
│  Proton-GE · Wine/Hangover · DXVK · VKD3D-Proton · FEX · Box64 │
│  gamescope · gamemode · mangohud · umu-run                     │
└──────────────────────────────┬────────────────────────────────┘
┌──────────────────────────────▼────────────────────────────────┐
│  لینوکس میزبان: کرنل (NTSYNC/binfmt/4K) + Mesa/Vulkan + GPU    │
└───────────────────────────────────────────────────────────────┘
```

**جریان اجرا:**
1. `sysinfo.detect()` → معماری، کرنل، صفحه، NTSYNC، Vulkan، GPU، ابزارها
2. `pe.inspect(exe)` → معماری بازی (x86/x64/ARM64/ARM64EC)
3. `runtimes.select(game, host)` → بهترین runtime (Proton روی x86، Hangover روی ARM)
4. `launch.build_plan()` → دستور + env + wrapperها + یادداشت‌ها (بر اساس پروفایل)
5. `prefix.ensure/apply_graphics` → prefix جدا + DLLهای DXVK/VKD3D
6. `launch.launch()` → اجرای واقعی + لاگ + ثبت در کتابخانه

---

## ۴. چک‌لیست کامل نیازمندی‌ها (چه چیزی لازم است / چه ساخته شد)

### ۴.۱. تشخیص و سلامت سیستم
- [x] تشخیص معماری (x86_64 / ARM64) و توزیع
- [x] نسخه کرنل + بررسی NTSYNC (≥6.14) و `/dev/ntsync`
- [x] اندازه صفحه حافظه (4K در برابر 16K/64K) + هشدار ARM64
- [x] Syscall User Dispatch (≥5.11)
- [x] تشخیص GPU (lspci → sysfs → device-tree)
- [x] تشخیص Vulkan (vulkaninfo → ICD files) + نسخه
- [x] RAM، دیسک، ویژگی‌های CPU (LSE/CRC32/FP برای ARM)
- [x] binfmt_misc + هندلرهای FEX/Box64
- [x] doctor با یافته‌های دوزبانه + امتیاز سلامت + راه‌حل عملی

### ۴.۲. کتابخانه و مدیریت بازی
- [x] افزودن بازی با تشخیص خودکار معماری از هدر PE (بدون اجرا)
- [x] تشخیص ARM64EC
- [x] کتابخانه JSON با id یکتا، آرگومان، workdir
- [x] لیست/جزئیات/حذف/به‌روزرسانی
- [x] prefix جدا per-game
- [x] شمارنده اجرا + آخرین اجرا
- [ ] کاتالوگ سازگاری عمومی (community DB) — فاز بعد
- [ ] نصب‌کننده خودکار runtimeهای ویندوزی (vcrun/dotnet) — فاز بعد

### ۴.۳. مدیریت runtime
- [x] کشف Proton (Steam + managed)، Wine، Hangover، FEX، Box64، DXVK، VKD3D، umu
- [x] نصب از GitHub Releases (proton-ge, dxvk, vkd3d-proton, hangover)
- [x] نصب آفلاین از آرشیو محلی (`--from-file`)
- [x] بررسی SHA256 (در صورت وجود digest در API)
- [x] استخراج امن tar/zip/deb (محافظت در برابر path traversal)
- [x] حذف runtime
- [x] انتخاب هوشمند runtime بر اساس معماری میزبان + بازی
- [ ] به‌روزرسانی خودکار runtimeها — فاز بعد
- [ ] دانلود Wine ARM64EC مستقل از Hangover — فاز بعد

### ۴.۴. موتور اجرا و تنظیم
- [x] پلن اجرا (dry-run) شفاف: دستور + env + یادداشت
- [x] مسیر Proton via umu-run + fallback مستقیم
- [x] مسیر Wine/Hangover با WINEPREFIX
- [x] اعمال DXVK/VKD3D در prefix + DLL override
- [x] پروفایل‌ها: performance / balanced / compatibility / battery / debug
- [x] NTSYNC خودکار + fallback fsync
- [x] ترجیح Wayland (unset DISPLAY برای Wine)
- [x] ARM64: envهای FEX (TSO) + Box64 (StrongMem/FastNan) per-profile
- [x] wrapperهای gamescope / gamemode / mangohud
- [x] کش شیدر per-game (DXVK/VKD3D/GL)
- [x] env سفارشی per-game (override)
- [x] لاگ اجرا + فایل پلن + لیست پروسه‌های در حال اجرا
- [ ] sandbox واقعی (bubblewrap) — فاز بعد (کلید config رزرو شده)
- [ ] HDR/VRR خودکار via gamescope — فاز بعد

### ۴.۵. رابط کاربری
- [x] CLI کامل با subcommandها و خروجی رنگی/دوزبانه
- [x] داشبورد وب (stdlib، بدون وابستگی) روی 0.0.0.0
- [x] دوزبانه فا/EN با RTL
- [x] کارت سیستم + یافته‌های doctor + امتیاز
- [x] کارت بازی + افزودن + پروفایل + اجرا/پلن/لاگ/حذف
- [x] مدیریت runtime + نصب با polling وضعیت
- [x] تنظیمات سراسری (toggleها)
- [ ] اعلان دسکتاپ — فاز بعد
- [ ] حالت session تمام‌صفحه (بوت مستقیم به دسکتاپ ویندوزی) — فاز بعد

### ۴.۶. بسته‌بندی و استقرار
- [x] نصب پرتابل روی هر توزیع (`install.sh`، بدون root، بدون package manager)
- [x] حذف‌کننده (`uninstall.sh`، با `--purge`)
- [x] بسته pip (`pyproject.toml`، بدون وابستگی)
- [x] ورودی دسکتاپ (`.desktop`)
- [x] فقط کتابخانه استاندارد پایتون 3.10+
- [ ] AppImage / Flatpak — فاز بعد
- [ ] ایمیج سیستم‌عامل اختصاصی (Buildroot/Yocto) — فاز بعد (مطابق سند تحقیق)

### ۴.۷. کیفیت و تست
- [x] ۶۰ تست واحد (PE، کتابخانه، config، موتور اجرا، runtime، doctor)
- [x] تست امنیتی استخراج آرشیو (path traversal)
- [x] تست پروفایل‌ها و wrapperها روی هر دو معماری
- [ ] CI روی ARM64 واقعی — فاز بعد
- [ ] ماتریس سازگاری بازی‌ها — فاز بعد

---

## ۵. پروفایل‌های اجرا

| پروفایل | WINEDEBUG | FEX TSO | Box64 StrongMem | FastNan/Round | کاربرد |
|---|---|---|---|---|---|
| **performance** | `-all` | 0 (خاموش) | 0 | روشن | حداکثر سرعت؛ اگر کرش تصادفی داشتید به balanced برگردید |
| **balanced** | `-all` | 1 | 1 | خاموش | پیش‌فرض پیشنهادی — سریع و صحیح |
| **compatibility** | `warn` | 1 | 2 | خاموش | بازی‌های مشکل‌دار |
| **battery** | `-all` | 1 | 1 | خاموش | + gamescope با `-r 60` |
| **debug** | `+seh,+loaddll` | 1 | 1 | خاموش | عیب‌یابی با لاگ کامل |

> خاموش‌کردن TSO در FEX و StrongMem در Box64 سرعت را بالا می‌برد ولی می‌تواند در بازی‌های چندنخی حساس باعث کرش شود — به همین دلیل پیش‌فرض `balanced` است.

---

## ۶. نصب و استفاده

```bash
# نصب پرتابل (هر توزیعی، بدون root)
./install.sh

# بررسی سیستم
simorgh doctor

# نصب بهترین runtime (x86_64)
simorgh runtime install proton-ge
# روی ARM64:
simorgh runtime install hangover

# افزودن و اجرای بازی
simorgh add "Cyberpunk" "/games/Cyberpunk/bin/x64/Cyberpunk2077.exe"
simorgh run cyberpunk --dry-run     # اول پلن را ببینید
simorgh run cyberpunk               # اجرای واقعی

# تنظیم per-game
simorgh tune cyberpunk --profile performance --gamescope true

# داشبورد وب
simorgh ui                          # http://localhost:8384
```

---

## ۷. محدودیت‌ها (صادقانه)

- **آنتی‌چیت سطح کرنل** (Valorant/CoD/BF6) قابل اجرا نیست — محدودیت ذاتی Wine/Proton.
- **درایور GPU** باید Vulkan 1.3 داشته باشد؛ روی ARM64 با Mali/PanVK نابالغ، DXVK کار نمی‌کند.
- **صفحه 16K** روی Apple Silicon نیاز به کرنل 4K یا muvm دارد؛ doctor هشدار می‌دهد.
- **AVX** روی ARM کند است (Wine 11.22+ اجرا می‌کند ولی با سربار).
- سیمرغ موتور جدیدی نیست؛ **کیفیت اجرا = کیفیت Wine/FEX/DXVK + درایور شما**.
- دانلود runtime به GitHub Releases نیاز دارد؛ در شبکه محدود از `--from-file` استفاده کنید.

---

## ۸. نقشه راه

- **v0.2:** به‌روزرسانی خودکار runtime، نصب‌کننده vcrun/dotnet، sandbox bubblewrap، اعلان دسکتاپ
- **v0.3:** کاتالوگ سازگاری، HDR/VRR، حالت session تمام‌صفحه، AppImage
- **v1.0:** ایمیج اختصاصی Buildroot/Yocto (سیمرغ به‌عنوان شل سیستم‌عامل — مطابق سند تحقیق قبلی)، OTA، فروشگاه برنامه
