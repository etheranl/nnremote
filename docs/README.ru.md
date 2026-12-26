<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="../assets/logo/nnremote-wordmark-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="../assets/logo/nnremote-wordmark-light.svg" />
    <img src="../assets/logo/nnremote-wordmark-light.svg" alt="NNRemote" width="420" />
  </picture>
</p>

<p align="center">
  <strong>Управляйте своими компьютерами откуда угодно — так же плавно, как сидя за ними.</strong><br/>
  Бесплатно 4K / 120fps · Отдельные окна приложений · Авто P2P NAT traversal · QR-подключение
</p>

<p align="center">
  <a href="../README.md">English</a> ·
  <a href="README.zh-CN.md">简体中文</a> ·
  <strong>Русский</strong> ·
  <a href="README.fr.md">Français</a>
</p>

<p align="center">
  <a href="https://github.com/etheranl/nnremote/releases/latest"><img src="https://img.shields.io/badge/Release-v0.1.1-38BDF8?style=flat-square" alt="Release" /></a>
  <a href="../CHANGELOG.md"><img src="https://img.shields.io/badge/Changelog-v0.1.1-34D399?style=flat-square" alt="Changelog" /></a>
  <img src="https://img.shields.io/badge/Platforms-macOS%20%7C%20Win%20%7C%20iOS%20%7C%20Android%20%7C%20Web-6366F1?style=flat-square" alt="Platforms" />
  <a href="../LICENSE-MIT"><img src="https://img.shields.io/badge/License-MIT%20%2F%20Apache--2.0-94A3B8?style=flat-square" alt="License" /></a>
</p>

---

## Интерфейс

Нативный интерфейс с эффектом матового стекла на macOS (и лёгкий нативный интерфейс Win32 на Windows) — готов к работе сразу после запуска.

<table>
  <tr>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-light.png" alt="NNRemote macOS Светлая тема" width="100%" /><br/>
      <sub><b>Светлая тема</b> — раздача этого компьютера слева, подключение справа</sub>
    </td>
    <td align="center" width="50%">
      <img src="../site/assets/nnremote-macos-dark.png" alt="NNRemote macOS Тёмная тема" width="100%" /><br/>
      <sub><b>Тёмная тема</b> — одноразовый QR-код, сохранённые хосты и диагностика NAT</sub>
    </td>
  </tr>
</table>

---

## Почему NNRemote?

Большинство программ удалённого рабочего стола заставляют идти на компромисс: коммерческие сервисы прячут 4K и высокую частоту кадров за подпиской и пропускают трафик через свои серверы, а бесплатные аналоги часто громоздки и тормозят при слабом Wi-Fi.

**NNRemote** создан для комфортной ежедневной работы без ограничений:

- **Мгновенный отклик даже на слабом Wi-Fi и 5G** — zero-copy конвейер видеокарты, выделенный скоростной канал для мыши (`0.35 мкс`) и встроенная SIMD-коррекция потерь GF(256) RS-FEC (ARM NEON / x86 SSSE3), восстанавливающая **99% кадров при 5% потерь** (включая 4K-кадры до `216 КБ`) без задержек на переотправку.
- **Открывайте одно нужное приложение, а не весь рабочий стол** — выводите любое окно с удалённого Mac или Windows как отдельное локальное окно (в Windows — с собственной иконкой на панели задач).
- **Бесплатное 4K / 120fps** — аппаратное ускорение H.264 и HEVC без регистрации и ограничений по времени.
- **Автоматический P2P NAT traversal из коробки** — режим **Auto P2P Hole-Punch** по умолчанию соединяет напрямую по LAN / IPv6 / Tailscale / UDP с UPnP/NAT-PMP, а при жёстком NAT автоматически использует шифрованный ретранслятор. Всегда доступны строгие приватные режимы `LAN + Tailscale`, `Tailscale Only` и свой ретранслятор.
- **Управление экраном уровня Parsec / UURemote** — живое масштабирование **Windows DPI** (`100%`–`300%`), смена разрешения и подгонка под экран клиента с автовозвратом при отключении, режимы **Fit / Fill / 1:1**, настройка FPS (`30/60/120`) и битрейта.
- **Звук, передача файлов и круглосуточный доступ** — системный звук **48 кГц стерео** без виртуальных драйверов, перетаскивание файлов с проверкой BLAKE3, работа в строке меню / трее, автозапуск, служба экрана блокировки/UAC в Windows и автопереподключение.
- **4 языка из коробки** — **English, 简体中文, Русский, Français** на всех 5 платформах.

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
| **Авто P2P / свой ретранслятор** | **✅ Оба встроены** | ✅ Свой сервер | ❌ Только облако | 🟡 LAN / VPN |
| **Изоляция LAN / Tailscale** | **✅ Fail-closed** | 🟡 Вручную | ❌ Нет | 🟡 Только LAN |
| **Защита от потерь Wi-Fi** | **✅ SIMD 0-RTT FEC** | 🟡 Снижение FPS | ✅ Проприетарная | 🟡 Базовая LAN |
| **QR без аккаунта** | **✅ Одноразовый QR** | 🟡 ID + пароль | ❌ Аккаунт | 🟡 PIN-код |
| **Размер установщика** | [Размеры файлов](https://github.com/etheranl/nnremote/releases/tag/v0.1.1) | 🟡 ~30 МБ (Flutter) | 🟡 ~113 МБ | 🟡 ~75 МБ (Qt) |
| **Браузер без установки** | **✅ WebRTC** | 🟡 Доп. настройка | ❌ Только клиент | ❌ Только клиент |

---

## Реальные замеры производительности

Все цифры получены на реальной релизной сборке (`nn-cli`) и воспроизводятся локально.

<p align="center">
  <img src="../assets/charts/perf-benchmarks.svg" alt="Замеры производительности NNRemote" width="100%" />
</p>

<details>
<summary><strong>Показать полную таблицу технических замеров (nn-cli)</strong></summary>

| Тест (`target/release/nn-cli`) | Результат | Комментарий |
| --- | --- | --- |
| Первое защищённое подключение (`bench-perf`) | **4.47 мс** | 1-RTT рукопожатие + RFC 9266 `tls-exporter` |
| Скоростной канал мыши (`bench-perf`) | **0.35 мкс/вызов** (`2.82M ops/s`) | В **201× быстрее** JSON RPC (`71.3 мкс`) |
| Клавиатура и клики (`bench-perf`) | **0.01 мкс/вызов** (`95.5M ops/s`) | В **6 807× быстрее**, `10 000/10 000` доставлено |
| Задержка управления под видео (`bench-d3`) | **p50 0.31 мс · p95 1.61 мс** | Нагрузка `340.1 Мбит/с`, `0` битых кадров |
| SIMD-восстановление 5 потерянных пакетов (`bench-fec`) | **8.9 мкс/кадр** (`2.64 ГБ/с`) | Кодирование `4.6 мкс` (`5.12 ГБ/с`); 0% потерь: `0.9 мкс` |
| Восстановление 4K-кадра 128 КБ (потеря 25 пакетов) | **210.4 мкс** (`594 МБ/с`) | **100%** 0-RTT восстановление при 5% и 10% потерь |

</details>

---

## Как это работает внутри

<p align="center">
  <img src="../assets/charts/architecture-pipeline.svg" alt="Архитектура NNRemote" width="100%" />
</p>

- **4 режима сети**: Auto P2P Hole-Punch (по умолчанию), только Wi-Fi + Tailscale (`Fail-Closed`), только Tailscale (`Fail-Closed`) или собственный ретранслятор ([`deploy/relay/README.md`](../deploy/relay/README.md)).
- **Все 5 платформ**: нативные клиенты для **macOS**, **Windows**, **iOS**, **Android** и браузерный **Web Viewer** на базе чистого Rust `str0m` WebRTC.

---

## Скачать готовые сборки (`v0.1.1`)

[Все файлы v0.1.1](https://github.com/etheranl/nnremote/releases/tag/v0.1.1) и [список изменений](../CHANGELOG.md).

| Платформа | Файл | Требования |
| --- | --- | --- |
| **macOS** | [`NNRemote-v0.1.1-macos-arm64.dmg`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-macos-arm64.dmg) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-macos-arm64.zip) | Apple Silicon, macOS 14+ |
| **Windows (Установщик)** | [`NNRemote-v0.1.1-windows-x64-setup.exe`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64-setup.exe) | Windows 10 2004+ / 11 (x64) + служба UAC |
| **Windows (Portable)** | [`NNRemote-v0.1.1-windows-x64.exe`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64.exe) / [`.zip`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-windows-x64.zip) | Один файл без установки |
| **Android** | [`NNRemote-v0.1.1-android-universal.apk`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/NNRemote-v0.1.1-android-universal.apk) | Android 8.0+ (`arm64-v8a` &amp; `x86_64`) |
| **Web / Linux &amp; macOS** | [`nn-web-v0.1.1-linux-x64.tar.gz`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-web-v0.1.1-linux-x64.tar.gz) / [`macos-arm64`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/nn-web-v0.1.1-macos-arm64.tar.gz) | Шлюз WebRTC для браузера |
| **Контрольные суммы** | [`SHA256SUMS.txt`](https://github.com/etheranl/nnremote/releases/download/v0.1.1/SHA256SUMS.txt) | `sha256sum -c SHA256SUMS.txt` |

В **Windows** версия и идентификатор коммита указаны в разделе **Настройки → Обновления**.

> [!IMPORTANT]
> **Android v0.1.0** подписан временным ключом. Удаление сотрёт локальные данные. Запишите настройки и убедитесь, что сможете снова выполнить сопряжение. Удалите старую версию, установите v0.1.1 и подключите устройства заново.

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
cargo run --release -p nn-cli -- bench-fec --frames 300 --frame-kb 24
```

Документация: [`docs/ARCHITECTURE.md`](ARCHITECTURE.md) · [`deploy/relay/README.md`](../deploy/relay/README.md) · Лицензия: [MIT](../LICENSE-MIT) / [Apache-2.0](../LICENSE-APACHE).
