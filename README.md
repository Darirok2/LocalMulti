# LocalMulti

Локальный LAN-лаунчер, P2P-менеджер модов и нативное ядро на **Rust + Tauri v2** с принципом **Zero-Overwrite** (папки игр и сторонние моды не модифицируются).

## Структура

- `core/protocol` — модели состояния, валидация UDP-пакетов, санитизация строк, `ModDiff`, IPC-схемы.
- `core/transport` — `trait Transport` и `LanTransport` (UDP Discovery с авто-broadcast + пул loopback-портов для теста на одном ПК).
- `core/daemon` — фоновый сервис `localmulti-daemon`:
  - read-only инспектор игр и античита,
  - рекурсивный сканер директорий,
  - поиск локальных обложек Steam (`librarycache`),
  - изолированное хранилище и P2P-синхронизация модов с проверкой SHA-256 (`mod_sync.rs`),
  - атомарный `config.json` и локальный TCP IPC с CSPRNG-токеном.
- `native/bridge` — `localmulti_bridge.dll` (безопасный парсер PE64 IAT, in-memory перехват `LoadLibraryW`/`LoadLibraryExW` для Steam-мостов и `ws2_32!sendto` для проброса LAN broadcast).
- `app/src-tauri` + `app/ui` — Tauri v2 лаунчер в стиле Steam (библиотека плиткой, hero-баннер страницы игры, интеграция с **Porthole CLI**, запуск с suspended-инъекцией моста).

## Быстрый старт

```powershell
.\run-launcher.ps1
```

Для теста в двух окнах на одном ПК нажмите **«2-е окно»** в лаунчере или запустите:

```powershell
.\run-launcher.ps1 -SecondInstance -NoBuild
```
