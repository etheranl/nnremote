<p align="center">
  <img src="../assets/logo/nnremote-wordmark.svg" alt="NNRemote Logo" width="420" />
</p>

<p align="center">
  <strong>Управляйте своими компьютерами откуда угодно — так же плавно, как сидя за ними.</strong><br/>
  Бесплатно 4K / 120fps · Отдельные окна приложений · Подключение по QR-коду · 100% приватность
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <strong>Русский</strong> ·
  <a href="README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Release-v0.1.0-38BDF8?style=flat-square" alt="Release" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-v0.1.0-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="Platforms" />
</p>

---

## Почему NNRemote?

Большинство программ удалённого рабочего стола заставляют идти на компромисс: коммерческие сервисы прячут 4K и высокую частоту кадров за платной подпиской и пропускают трафик через свои серверы, а бесплатные аналоги часто громоздки и тормозят при слабом Wi-Fi.

**NNRemote** создан для комфортной ежедневной работы без ограничений:

- **Мгновенный отклик даже на слабом Wi-Fi и 5G** — аппаратное ускорение видеокарты, выделенный скоростной канал для мыши и клавиатуры (`0.41 мкс`), а встроенная защита от потерь мгновенно восстанавливает **99% кадров при 5% потерь пакетов** без задержек на переотправку.
- **Открывайте одно нужное приложение, а не весь рабочий стол** — выводите любое окно с удалённого Mac или Windows как отдельное локальное окно (в Windows — даже с собственной иконкой на панели задач).
- **Бесплатный 4K / 120fps без подписок** — полноценное аппаратное кодирование H.264 / HEVC без лимитов по разрешению, времени и регистрации аккаунта.
- **Подключение по QR-коду за секунду** — отсканируйте одноразовый QR-код с телефона или браузера, и в дальнейшем переподключайтесь одним нажатием.
- **100% приватность** — прямое соединение по Wi-Fi/LAN, через Tailscale или ваш собственный ретранслятор. Никаких чужих облаков.
- **Поддержка 4 языков из коробки** — **English, 简体中文, Русский, Français** на всех 5 платформах. Язык системы определяется автоматически, его можно переключить в любой момент.

---

## Сравнение с популярными решениями

<p align="center">
  <img src="../assets/charts/competitor-comparison.svg" alt="Сравнение NNRemote с популярными решениями" width="100%" />
</p>

<p align="center">
  <img src="../assets/charts/perf-vs-competitors.svg" alt="Сравнение производительности NNRemote" width="100%" />
</p>

| Возможность | **NNRemote** | RustDesk | UURemote | Moonlight |
| --- | :---: | :---: | :---: | :---: |
| **4K / 120fps** | **✅ Бесплатно** | ✅ Бесплатно | 💰 Платный VIP | ✅ Бесплатно |
| **Отдельное окно** | **✅ Нативно** | ❌ Весь экран | 🟡 Мини-окно | ❌ Весь экран |
| **Без облака / свой сервер** | **✅ Полный контроль** | ✅ Свой сервер | ❌ Только облако | 🟡 LAN / VPN |
| **Изоляция LAN / Tailscale** | **✅ Fail-closed** | 🟡 Вручную | ❌ Нет | 🟡 Только LAN |
| **Защита от потерь Wi-Fi** | **✅ 0-RTT FEC** | 🟡 Снижение FPS | ✅ Проприетарная | 🟡 Базовая LAN |
| **QR без аккаунта** | **✅ Одноразовый QR** | 🟡 ID + пароль | ❌ Аккаунт | 🟡 PIN-код |
| **Размер приложения** | **✅ 18 МБ** | 🟡 Тяжёлое (Flutter) | 🟡 Тяжёлое | ✅ Лёгкое |
| **Браузер без установки** | **✅ WebRTC** | 🟡 Доп. настройка | ❌ Только клиент | ❌ Только клиент |

---

## Реальные замеры производительности

Все цифры получены на реальной релизной сборке (`nn-cli`) и легко воспроизводятся локально.

<p align="center">
  <img src="../assets/charts/perf-benchmarks.svg" alt="Замеры производительности NNRemote" width="100%" />
</p>

<details>
<summary><strong>Показать полную таблицу технических замеров (nn-cli)</strong></summary>

| Тест (`target/release/nn-cli`) | Результат | Комментарий |
| --- | --- | --- |
| Первое защищённое подключение (`bench-perf`) | **5.17 мс** | 1-RTT рукопожатие + RFC 9266 `tls-exporter` |
| Скоростной канал мыши (`bench-perf`) | **0.41 мкс/вызов** (`2.44M ops/s`) | В **153.6× быстрее** JSON RPC (`62.9 мкс`) |
| Клавиатура и клики (`bench-perf`) | **0.02 мкс/вызов** (`63.7M ops/s`) | В **4 006.6× быстрее**, `10 000/10 000` доставлено |
| Задержка управления под видео (`bench-d3`) | **p50 0.31 мс · p95 1.61 мс** | Нагрузка `340.1 Мбит/с`, `0` битых кадров |
| Восстановление 5 потерянных пакетов (`bench-fec`) | **44.8 мкс/кадр** (`523.4 МБ/с`) | 0% потерь: `0.3 мкс` (`88.7 ГБ/с`) |
| Выживаемость кадров (5% / 10% / серия 4 пакета) | **99% / 96% / 100% 0-RTT** | Без FEC: `25% / 10% / 0%` |

</details>

---

## Как это работает внутри

<p align="center">
  <img src="../assets/charts/architecture-pipeline.svg" alt="Архитектура NNRemote" width="100%" />
</p>

- **3 режима приватности сети**: Wi-Fi + Tailscale (по умолчанию), только Tailscale (`Fail-Closed`), либо интернет через свой ретранслятор [`deploy/iroh-relay.toml`](../deploy/iroh-relay.toml).
- **Все 5 платформ**: нативные клиенты для **macOS**, **Windows**, **iOS**, **Android** и браузерный **Web Viewer** на базе чистого Rust `str0m` WebRTC.

---

## Скачать готовые сборки

Скачайте последнюю версию на странице **[GitHub Releases](https://github.com/etheranl/nnremote/releases/latest)** (история изменений: [`CHANGELOG.md`](../CHANGELOG.md)):

| Платформа | Файл | Требования |
| --- | --- | --- |
| **macOS** | `NNRemote-v0.1.0-macos-arm64.dmg` / `.zip` | Apple Silicon, macOS 14+ |
| **Windows** | `NNRemote-v0.1.0-windows-x64.exe` / `.zip` | Windows 10 2004+ / 11 (x64) |
| **Android** | `NNRemote-v0.1.0-android-universal.apk` | Android 8.0+ |
| **Web / Linux** | `nn-web-v0.1.0-linux-x64.tar.gz` | Шлюз WebRTC для браузера |
| **Контрольные суммы** | `SHA256SUMS.txt` | `sha256sum -c SHA256SUMS.txt` |

---

## Быстрый старт (из исходников)

```bash
# macOS (Apple Silicon, macOS 14+)
./apps/macos/package-app.sh release && open apps/macos/dist/NNRemote.app

# Web Viewer (без установки клиента)
cargo run --release -p nn-web -- --bind 127.0.0.1:8420

# Воспроизвести все тесты и бенчмарки
cargo test --workspace
cargo run --release -p nn-cli -- bench-perf
cargo run --release -p nn-cli -- bench-d3 --congestion bbr3
cargo run --release -p nn-cli -- bench-fec
```

Подробная техническая документация: [`docs/ARCHITECTURE.md`](ARCHITECTURE.md).
