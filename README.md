# 🦅 Simorgh — سیمرغ

**یک لایه اجرای تمیز و سریع برای بازی‌های ویندوزی — روی هر لینوکس، x86_64 و ARM64.**

سیمرغ یک سیستم واحد است که روی هر توزیع لینوکس نصب می‌شود، سخت‌افزار/کرنل/GPU شما را تشخیص می‌دهد، بهترین پشته اجرا را می‌چیند و بازی‌های ویندوزی را با تنظیمات بهینه per-game اجرا می‌کند. الهام‌گرفته از **Proton، Hangover، Winlator، Lutris، Bottles و SteamOS** — همه در یک تجربه یکپارچه.

> بدون هیچ وابستگی خارجی — فقط کتابخانه استاندارد پایتون 3.10+.

---

## ✨ چه کاری می‌کند

- **Doctor هوشمند:** معماری، کرنل، NTSYNC، اندازه صفحه، Vulkan، GPU، RAM و ابزارها را بررسی می‌کند و دقیقاً می‌گوید چه کم است و چطور رفعش کنید (با امتیاز سلامت).
- **تشخیص خودکار بازی:** معماری هر `.exe` را از هدر PE می‌خواند (x86 / x64 / ARM64 / ARM64EC) — بدون اجرا.
- **انتخاب هوشمند runtime:** روی x86_64 → Proton-GE/Wine؛ روی ARM64 → Hangover (FEX برای x64، Box64 برای x86).
- **Prefix جدا per-game:** تنظیمات و DLLهای هر بازی ایزوله است (الگوی Winlator/Bottles).
- **پروفایل‌های تنظیم:** performance / balanced / compatibility / battery / debug — با تنظیم خودکار FEX/Box64/DXVK/NTSYNC.
- **پلن اجرای شفاف:** قبل از اجرا، دستور + محیط + یادداشت‌ها را ببینید (`--dry-run`).
- **یکپارچه‌سازی:** GameMode، Gamescope، MangoHud، کش شیدر، Wayland.
- **داشبورد وب دوزبانه (فا/EN):** مدیریت بازی‌ها، runtimeها و تنظیمات از مرورگر.

## 🚀 نصب سریع (هر توزیعی، بدون root)

```bash
./install.sh
simorgh doctor
```

## 🎮 استفاده

```bash
# نصب runtime (x86_64)
simorgh runtime install proton-ge
# روی ARM64:
simorgh runtime install hangover

# افزودن بازی
simorgh add "My Game" /path/to/game.exe

# دیدن پلن اجرا، سپس اجرا
simorgh run my-game --dry-run
simorgh run my-game

# تنظیم per-game
simorgh tune my-game --profile performance --gamescope true

# داشبورد وب
simorgh ui        # http://localhost:8384
```

نصب آفلاین runtime (شبکه محدود):
```bash
simorgh runtime install dxvk --from-file ./dxvk-2.7.tar.gz
```

## 🧠 معماری

```
کاربر → CLI / داشبورد وب
        → هسته (sysinfo+doctor · games · runtimes · launch · pe · prefix · config)
        → اجراگرهای بیرونی (Proton · Wine/Hangover · DXVK · VKD3D · FEX · Box64)
        → لینوکس میزبان (کرنل + Mesa/Vulkan + GPU)
```

سیمرغ **امولاتور جدیدی نیست**؛ موتورهای بالغ را هوشمندانه می‌چیند. ارزش آن در تشخیص خودکار، تنظیم per-game و تجربه کاربری یکپارچه است.

## 📚 مستندات

- [`docs/ARCHITECTURE.fa.md`](docs/ARCHITECTURE.fa.md) — معماری کامل، جدول الگوگیری از هر پروژه، چک‌لیست نیازمندی‌ها (ساخته‌شده/برنامه‌ریزی‌شده)، پروفایل‌ها، نقشه راه
- [`docs/research-windows-on-arm64-linux.fa.md`](docs/research-windows-on-arm64-linux.fa.md) — تحقیق پایه: اجرای ویندوز روی لینوکس ARM64 و نقشه راه سیستم‌عامل

## 🧪 تست

```bash
python3 -m unittest discover -s tests -v   # ۶۰ تست
```

## 📁 ساختار

```
simorgh/
  cli.py              # رابط خط فرمان
  core/
    sysinfo.py        # تشخیص سیستم + doctor
    pe.py             # تشخیص معماری exe.
    games.py          # کتابخانه بازی
    runtimes.py       # کشف/نصب/انتخاب runtime
    prefix.py         # prefix per-game + DXVK/VKD3D
    launch.py         # موتور پلن + پروفایل‌ها + اجرا
    config.py         # تنظیمات سراسری
    util.py           # ابزارهای مشترک
  web/
    server.py         # داشبورد وب (stdlib)
    static/           # HTML/CSS/JS دوزبانه
tests/                # ۶۰ تست واحد
examples/             # نمونه PE مصنوعی برای تست تشخیص
install.sh / uninstall.sh / pyproject.toml
```

## ⚠️ محدودیت‌ها (صادقانه)

- آنتی‌چیت سطح کرنل (Valorant/CoD/BF6) قابل اجرا نیست.
- DXVK به درایور Vulkan 1.3 نیاز دارد.
- صفحه 16K (Apple Silicon) نیاز به کرنل 4K یا muvm دارد.
- کیفیت اجرا = کیفیت Wine/FEX/DXVK + درایور شما؛ سیمرغ آن‌ها را بهینه می‌چیند.

## 🗺️ نقشه راه

v0.2: به‌روزرسانی خودکار، sandbox، اعلان دسکتاپ · v0.3: کاتالوگ سازگاری، HDR/VRR، AppImage · v1.0: ایمیج اختصاصی سیستم‌عامل (سیمرغ به‌عنوان شل) + OTA

## 📄 پیش‌زمینه تحقیق

این پروژه بر پایه تحقیق کامل [`docs/research-windows-on-arm64-linux.fa.md`](docs/research-windows-on-arm64-linux.fa.md) ساخته شده که وضعیت اکوسیستم (Wine 11.x، FEX، Box64، Hangover، Proton ARM/Steam Frame، CrossOver، Asahi) را تا نوامبر ۲۰۲۶ بررسی می‌کند.

---

**Simorgh** — named after the mythical Persian bird of wisdom. 🦅
