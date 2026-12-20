# Разработка плагинов LocalMulti (`v1.0.0`)

> **Веб-версия с оглавлением, копированием кода и примерами на PowerShell/Python:** [darirok2.github.io/LocalMulti/plugins/](https://darirok2.github.io/LocalMulti/plugins/)

Система плагинов LocalMulti позволяет сообществу добавлять рецепты совместимости для игр, палитры тем, переводы, хуки жизненного цикла, безопасные UI-виджеты и альтернативные сетевые мосты **без пересборки ядра**.

## Инварианты безопасности

1. **Zero-Overwrite:** ядро двусторонне проверяет пути (`assert_path_outside_game_dir`): плагинам запрещено писать внутрь папки игры или указывать родительский каталог игры; отклоняются `..`, относительные пути, device-префиксы (`\\.\`, `\??\`) и потоки NTFS ADS (`:stream`).
2. **Zero-Telemetry:** внешние сетевые запросы по умолчанию запрещены. Каталоги плагинов (`registry.json`) проверяются только вручную по нажатию пользователя.
3. **Строгий CSP:** произвольный JavaScript в WebView не выполняется. Расширение интерфейса главного окна и внешнего оверлея строится только через декларативный JSON (`UiNode`), который ядро рендерит чистым DOM API.
4. **Изоляция процессов:** воркеры JSON-RPC 2.0 запускаются как отдельные процессы под Win32 `JobObject` (`KILL_ON_JOB_CLOSE`), с жёсткими таймаутами, лимитом строки `1 МиБ`, проверкой `id` и отдельным логом `stderr` в `%LOCALAPPDATA%\LocalMulti\logs\plugins\<id>.log`.
5. **Запрет подмены переменных ядра:** `extra_env` из рецептов и хуков не может переопределять `LOCALMULTI_*`, `PATH`, `COMSPEC`, `COR_PROFILER`, `DOTNET_STARTUP_HOOKS`, `LD_PRELOAD`, `DOORSTOP_*` и другие переменные загрузчиков.

## Быстрый старт за 5 минут

1. Создайте папку плагина с `plugin.json` (см. примеры в [`examples/plugins/`](../examples/plugins/)).
2. При необходимости добавьте `recipe.json`, `theme.json`, `locales/ru.json` или скрипт/бинарник в `bin/`.
3. Упакуйте содержимое в ZIP-архив с расширением `.lmplugin` (или `.zip`).
4. Откройте в лаунчере **Настройки → Плагины → Установить (.lmplugin)**.
5. Для плагинов с правами уровня `Elevated` или `High` (`process.spawn`, `network.local`, `network.internet`) потребуется явное подтверждение прав в интерфейсе.

## Структура пакета `.lmplugin`

```text
%LOCALAPPDATA%\LocalMulti\plugins\<plugin-id>\
  plugin.json       # Манифест (обязателен)
  recipe.json       # Рецепт совместимости игр (опционально)
  theme.json        # Палитра оформления #RRGGBB (опционально)
  locales\*.json    # Словари локализации (опционально)
  assets\           # PNG или безопасные SVG (без скриптов и событий)
  bin\              # Воркер JSON-RPC 2.0 или нативная DLL моста
```

## JSON-схемы декларативных форматов

| Файл | Схема |
|---|---|
| `plugin.json` | [`schemas/plugin.schema.json`](../schemas/plugin.schema.json) |
| `recipe.json` | [`schemas/recipe.schema.json`](../schemas/recipe.schema.json) |
| `theme.json` | [`schemas/theme.schema.json`](../schemas/theme.schema.json) |
| `locales/*.json` | [`schemas/locale.schema.json`](../schemas/locale.schema.json) |
| `registry.json` | [`schemas/registry.schema.json`](../schemas/registry.schema.json) |

### Приоритет конфликтов рецептов

`настройки игрока` > `включённые плагины` > `встроенные правила ядра`.

## Модель разрешений (`permissions`)

| Право | Риск | Назначение |
|---|---|---|
| `ui.theme` | `green` | Регистрация палитр `theme.json` |
| `ui.locale` | `green` | Добавление словарей `locales/*.json` |
| `game.recipe` | `green` | Параметры запуска, `skip_iat_modules`, `abi_aliases`, пути сохранений |
| `ui.slots` | `low` | Декларативные `UiNode` элементы в разрешённых слотах |
| `plugin.storage` | `low` | Собственная папка `LOCALMULTI_PLUGIN_DATA_DIR` (`plugin-data\<id>\`) |
| `bridge.provider` | `medium` | Регистрация сменного LAN-моста |
| `process.spawn` | `elevated` | Запуск воркера из `bin/` (или `powershell.exe -File bin/*.ps1`) под `JobObject` |
| `network.local` | `elevated` | Локальные сокеты (LAN / loopback) |
| `network.internet` | `high` | Внешние сетевые подключения |

## Протокол воркера JSON-RPC 2.0 (`stdio`)

Обмен идёт построчно в UTF-8 (`\n`). Каждый запрос содержит `{"jsonrpc":"2.0","id":1,"method":"...","params":{...}}`.

### Обязательные методы жизненного цикла

- `plugin.init` → `{"ok": true}` (параметры: `api_version`, `launcher_version`)
- `plugin.shutdown` → `{"ok": true}`

### `LaunchHook`

- `hook.before_launch` (параметры: `game_id`, `game_name`, `engine`, `steam_app_id`, `exe_path`, `game_dir`)
- `hook.after_launch` (параметры: `game_id`, `game_name`, `pid`, `exe_path`, `game_dir`)
- `hook.on_game_exit` (параметры: `game_id`, `game_name`, `game_dir`, `elapsed_secs`)

Ответ:

```json
{
  "ok": true,
  "extra_args": [],
  "extra_env": {},
  "message": "Optional status",
  "warnings": []
}
```

### `BridgeProvider`

- `bridge.prepare_runtime` → `{"dll_path": "...", "file_redirects": {}, "extra_env": {}}` (путь проверяется на Zero-Overwrite).

### `TunnelProvider` (контракт воркера)

- `tunnel.start_host`, `tunnel.start_client`, `tunnel.stop`.

### `UiNode` слоты

- `ui.render_slot` (параметры: `slot`, `context`) → возвращает JSON-массив узлов `UiNode`.
- `ui.invoke_action` (параметры: `action_id`, `values`) → возвращает произвольный JSON-результат.

Поддерживаемые типы узлов `UiNode`: `group`, `text`, `badge`, `button`, `toggle`, `input`, `select`, `progress`, `kv_list`.

Разрешённые слоты:
- Главное окно: `library.toolbar`, `game.actions`, `game.diagnostics`, `lobby.panel`, `settings.tab`
- Внешний оверлей: `overlay.actions`, `overlay.widgets`, `overlay.notifications`

## Проверка целостности и децентрализованные каталоги

- Поддерживается ручная подписка на HTTPS `registry.json` с несколькими зеркалами (`mirrors`).
- Пакеты проверяются по `SHA-256`; если каталог содержит `public_key_hex`, каждый пакет обязан иметь валидную подпись `Ed25519` (`signature_hex`, 128 hex-символов).
- Для диагностики проблем лаунчер можно запустить с флагом `--safe-mode` (все сторонние плагины отключены).
