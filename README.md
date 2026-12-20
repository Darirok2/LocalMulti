<div align="center">

# LocalMulti

**Играйте с друзьями по сети, LAN или через P2P — без лишних серверов и без изменения файлов игр.**

[![Release](https://img.shields.io/badge/release-v1.0.0-3B82F6?style=flat-square)](https://github.com/Darirok2/LocalMulti/releases/latest)
[![Platform](https://img.shields.io/badge/platform-Windows%20x64-131822?style=flat-square)](https://github.com/Darirok2/LocalMulti/releases/latest)
[![License](https://img.shields.io/badge/license-MIT-22C55E?style=flat-square)](Cargo.toml)
[![Privacy](https://img.shields.io/badge/telemetry-zero-22C55E?style=flat-square)](https://darirok2.github.io/LocalMulti/)

[Скачать v1.0.0](https://github.com/Darirok2/LocalMulti/releases/latest) · [Сайт проекта](https://darirok2.github.io/LocalMulti/) · [Документация плагинов](https://darirok2.github.io/LocalMulti/plugins/)

</div>

---

## Как это выглядит

### Создание комнаты и быстрый вход по ссылке

![Создание комнаты и подключение в LocalMulti](docs/media/demo-coop-flow.gif)

### Внешний оверлей поверх игры (лобби, чат, достижения, заметки, моды)

![Внешний оверлей LocalMulti поверх игры](docs/media/demo-overlay.gif)

### Студия тем и менеджер плагинов

![Переключение тем и менеджер плагинов LocalMulti](docs/media/demo-themes-plugins.gif)

---

## Возможности

- **Игры остаются нетронутыми.** Моды, настройки, кэши и сохранения хранятся отдельно от папок игр.
- **Прямая связь с друзьями.** Встроенный P2P-туннель работает без аренды серверов — отправьте другу ссылку вида `LM-…`, и комната откроется сама.
- **Поддержка локальных сетей и VPN.** Работает в домашнем Wi-Fi, LAN, Radmin VPN и через Porthole.
- **Удобный оверлей поверх игры.** Лобби, чат комнаты, заметки с закреплением, список модов и достижения прямо во время игры (`Shift+Tab` или `Alt+L`).
- **Синхронизация модов и сохранений.** Проверка совпадения модов перед стартом, разные слоты сохранений, автобэкап при выходе и «Эстафета мира».
- **Расширяемость через плагины.** Свои темы, пресеты совместимости игр, виджеты и расширения без пересборки приложения.

---

## Быстрый старт за 3 шага

1. **Скачайте и установите** `LocalMulti-Setup-v1.0.0-win64.exe` (или распакуйте Portable ZIP) со [страницы релизов](https://github.com/Darirok2/LocalMulti/releases/latest).
2. **Добавьте игры** кнопкой **«Найти из магазинов»** или укажите свою папку с играми.
3. **Нажмите «Создать комнату и код»** и отправьте другу кнопку **«Копировать ссылку»** — ему достаточно перейти по ссылке, чтобы подключиться.

---

## Для разработчиков и авторов плагинов

- **Веб-портал по разработке плагинов:** [darirok2.github.io/LocalMulti/plugins/](https://darirok2.github.io/LocalMulti/plugins/)
- **Руководство в репозитории:** [`docs/PLUGINS.md`](docs/PLUGINS.md)
- **Готовые примеры плагинов:** [`examples/plugins/`](examples/plugins/)
- **JSON-схемы манифестов и тем:** [`schemas/`](schemas/)
- **Матрица совместимости игр и движков:** [`docs/COMPATIBILITY.md`](docs/COMPATIBILITY.md)
- **Спецификация протокола мостов:** [`docs/SHIM_IPC.md`](docs/SHIM_IPC.md)

<details>
<summary>Сборка из исходников (Rust + Tauri v2)</summary>

```powershell
# Проверка форматирования, линтера, тестов и зависимостей
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo nextest run --workspace --locked
cargo deny check advisories licenses bans sources

# Сборка релиза (Portable ZIP + Setup.exe + SHA256SUMS.txt)
.\build-release.ps1 -Version v1.0.0
```

Для проверки в двух окнах на одном ПК нажмите **«2-е окно»** в лаунчере или выполните:

```powershell
.\run-launcher.ps1 -SecondInstance -NoBuild
```

</details>

---

## Приватность

В LocalMulti нет телеметрии, аналитики и обязательных учётных записей. Коды приглашений в веб-ссылке (`#LM-…`) разбираются локально в браузере и не передаются на сервер.

## Лицензия

[MIT](Cargo.toml)
