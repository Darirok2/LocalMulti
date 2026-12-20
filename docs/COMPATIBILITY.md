# Матрица совместимости LocalMulti (`v1.0.0`)

Эта страница честно описывает фактический статус поддержки движков, архитектур, сетевых стеков, модов и Steam Workshop в `LocalMulti v1.0.0`.

## Архитектура процессов

| Тип бинарника | Статус | Примечание |
|---|---|---|
| **Windows x64 (`PE32+`)** | Поддерживается | Early Bird `QueueUserAPC` инъекция `localmulti_bridge.dll` + PE64 IAT-перехват |
| **Windows x86 (`PE32`)** | Только прямой запуск | Инспектор определяет `arch: "x86"` и безопасно блокирует инъекцию 64-bit DLL |

## Движки игр

| Движок | Определение инспектором | LAN-мост | Особенности |
|---|---|---|---|
| **Unity Mono (2018–2022)** | Да | Да | Поддержка BepInEx 5/6 и UGS Mono-патчинга |
| **Unity CoreCLR** | Да | Да | Проверено на реальных проектах |
| **Unity IL2CPP** | Да | Да | WinSock DNS-редирект для Photon; сканирование `global-metadata.dat` |
| **Unity 6 DX12 Agility SDK** | Да | Да | Early Bird APC предотвращает вылеты `mimalloc`; внешний оверлей без GPU-хуков |
| **Unreal Engine 4 / 5** | Да | Да | Запуск `*-Win64-Shipping.exe`; детект `D3D12Core.dll` в подпапках |
| **Godot** | Да | Да (x64) | Автоматический ASCII-безопасный путь для Workshop |
| **Source 2** | Да | По режиму | Поиск `.exe` в `game\bin\win64\` |
| **Source Engine (Source 1)** | Да | x64 / прямой запуск для x86 | Предпочтение x64 бинарника при наличии |
| **GoldSrc** | Да | Прямой запуск | 32-bit движок |
| **.NET / XNA / FNA / MonoGame** | Да | x64 / прямой запуск для x86 | Распознавание `Microsoft.Xna.Framework.dll`, `FNA.dll`, `MonoGame.Framework.dll` |
| **GameMaker** | Да | Да (x64) | Базовая поддержка |

## Сетевые бэкенды и облачные сервисы

| Сервис | Статус | Детали |
|---|---|---|
| **Steamworks (внешний `gbe_fork`)** | Рекомендуемый по умолчанию | Стабильная работа лобби, P2P, оверлея и ачивок |
| **Встроенный `lm_sw_shim64.dll`** | Экспериментальный | Включается только вручную в карточке игры; clean-room прототип |
| **Внешний EOS LAN-мост** | Рекомендуемый для EOS | Изолированная генерация `NemirtingasEpicEmu.json` с солёным `epicid` |
| **Встроенный `lm_eos_shim64.dll`** | Экспериментальный | Включается только вручную; clean-room прототип |
| **Photon PUN2 / Realtime** | Работает (LAN / `iroh`) | Встроенный локальный UDP ENet-сервер (`5058/5055/5056`) с изоляцией комнат по `(app_id, room_name)` и `flow_id`-мультиплексированием UDP в `iroh` |
| **UGS Authentication / CloudSave** | Частично (Mono/CoreCLR) | Локальный HTTP-эмулятор сохранений; IL2CPP/HTTPS-ограничения без TLS-хука |
| **PlayFab / UGS Lobbies / Vivox** | Детектируются | Оффлайн-эмуляция отсутствует; для игр вроде Valheim используйте прямой Steam/LAN режим |
| **GOG Galaxy / EA / Ubisoft / Xbox GDK / Discord GameSDK** | Детектируются | Выводятся в стек диагностики; облачная авторизация не обходится |

## Моды и Steam Workshop

- **BepInEx 5/6 (Zero-Overwrite):** изолированная подготовка в `%LOCALAPPDATA%\LocalMulti\runtime\<slug>\` (включая `dotnet/` и `DOORSTOP_CLR_*` для BepInEx 6 IL2CPP), P2P-синхронизация с `sync_token` и проверкой `SHA-256` (выровненный лимит `512 МиБ`).
- **Steam Workshop:** автоматическое чтение `mods.json` и `libraryfolders.vdf` (вторичные диски Steam), перехват `ISteamUGC::GetItemInstallInfo` (v021), доставка `DownloadItemResult_t`/`ItemInstalled_t` в классический `RunCallbacks` и `ManualDispatch`, живая синхронизация пакетов в комнате.
- **Ограничения:** загрузка модов форматов MelonLoader, UE4SS и Unreal `.pak` (`~mods`) требует отдельного загрузчика/виртуализации и пока не автоматизирована.

## Античиты и DRM

LocalMulti **не обходит** античиты (`EAC`, `BattlEye`, `VAC`) и DRM (`SteamStub`, `Denuvo`, `Arxan`). При обнаружении античита инъекция моста в память автоматически блокируется.

## Диагностика сбоев

Если игра закрылась сразу после запуска, откройте **Crash Guard → Собрать отчёт (.zip)**. Архив содержит очищенные от личных путей, токенов и не-loopback IP логи (`bridge.log`, `Player.log`, `steam_settings.txt`).
