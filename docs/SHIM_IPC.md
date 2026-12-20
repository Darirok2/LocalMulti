# Спецификация `LM-SHIM-IPC v1`

`LM-SHIM-IPC v1` — локальный протокол обмена между процессом сетевого моста (встроенные шимы, адаптеры или сторонние `BridgeProvider`-плагины) и ядром `core/lan-mesh` внутри `localmulti-daemon`.

## Переменные окружения, передаваемые в процесс игры

| Переменная | Описание |
|---|---|
| `LOCALMULTI_SHIM_ENDPOINT` | Loopback адрес `127.0.0.1:<port>` локального IPC-сервера `core/lan-mesh` |
| `LOCALMULTI_SHIM_TOKEN` | Одноразовый CSPRNG-токен сессии для `Hello` |
| `LOCALMULTI_PLAYER_NAME` | Отображаемое имя игрока |
| `LOCALMULTI_GAME_DIR` | Канонический путь к папке игры (строго read-only) |
| `LOCALMULTI_ABI_ALIASES` | Алиасы версий интерфейсов в формате `OldVer=NewVer;OldVer2=NewVer2` |
| `LOCALMULTI_SKIP_IAT_MODULES` | Имена DLL через запятую, исключаемые из IAT-перехвата |
| `LOCALMULTI_DNS_REDIRECTS` | Правила перенаправления `getaddrinfo`/`GetAddrInfoW` (`host=ip;*.domain=ip`) |
| `LOCALMULTI_OVERLAY_EVENTS_FILE` | Путь к JSONL-файлу событий для внешнего оверлея |
| `LOCALMULTI_LOCAL_DLC_IDS` | Список реально установленных локальных DLC AppID из `appmanifest_<appId>.acf` (read-only) |

## Канал управления (UTF-8 JSON Lines)

Ограничения сервера:
- Максимальная длина строки: `MAX_SHIM_LINE_BYTES` (лимит enforced через `Read::take`).
- Одновременных подключений шимов: не более `16`.
- Известных удалённых пиров: не более `64`; лобби: не более `64`.
- Молчащие пиры (`>= 15 с`) автоматически вытесняются с рассылкой `PeerLeft` и сбросом `mux.reset_peer`.
- Авторизация выполняется constant-time сравнением токена; при неверном токене соединение закрывается немедленно.

## Авторизация TCP-синхронизации (`ModSyncServer`)

Каждый `ModSyncServer` генерирует одноразовый 24-байтный CSPRNG `sync_token` и передаёт его участнику в `JoinAccept.modSyncToken`. Запросы на скачивание модов, сохранений, мостов и Workshop-пакетов без валидного `token` отклоняются с ошибкой авторизации (constant-time сравнение).

## Мультиплексирование UDP в `iroh`-туннеле

- Кадры datagram несут заголовок `[port_idx: u8, flow_hi: u8, flow_lo: u8, payload...]`.
- Крупные UDP-пакеты (`uni-stream`) несут заголовок `[0x02, port_idx, flow_hi, flow_lo, len_hi, len_lo]`.
- `flow_id` (`u16`) изолирует до `64` одновременных локальных UDP-сокетов на одном проброшенном порту (например, игровой сокет Photon и отдельный сокет PhotonVoice).

### Рукопожатие

Запрос от моста (`Hello`):

```json
{
  "type": "hello",
  "protocolVersion": 1,
  "token": "<LOCALMULTI_SHIM_TOKEN>",
  "displayName": "PlayerOne"
}
```

Ответ от демона (`Welcome`):

```json
{
  "type": "welcome",
  "localPeerId": 123456,
  "peers": []
}
```

### Основные команды лобби и P2P

- `LobbyCreate`, `LobbyJoin`, `LobbyLeave`, `LobbySearch`, `LobbySetData`, `LobbySetMemberData`, `LobbyInvite`
- `P2PSend` (режимы надёжности: `Unreliable`, `ReliableUnordered`, `ReliableOrdered`)

### Push-события от демона

- `PeerJoined`, `PeerLeft`, `LobbyUpdated`, `LobbyJoinRequested`, `P2PPacket`, `Error`

## Ограничения P2P-мультиплексора (`core/lan-mesh`)

- Максимум фрагментов на сообщение: `256` (`MAX_FRAGS_PER_MESSAGE`).
- Максимум активных сборок (reassembly): `64` записи, общий бюджет `4 МиБ`.
- Максимум буферизованных out-of-order пакетов: `256` на пару `(peer, channel)`.
- Максимум unacked in-flight фрагментов: `2048`.
- `Unreliable`-пакеты ограничены `MAX_FRAGMENT_PAYLOAD`.
- `ReliableUnordered` дедуплицируется скользящим окном (`512` seq на канал).

## События внешнего оверлея (`LOCALMULTI_OVERLAY_EVENTS_FILE`)

Каждая строка файла — JSON-объект с полем `"type"`:

```json
{"type":"achievement_unlocked","apiName":"ACH_FIRST_WIN","source":"sw-shim"}
{"type":"open_invite_dialog","lobbyId":"109775241000000000","source":"sw-shim"}
{"type":"open_overlay","dialog":"friends","source":"eos-shim"}
```
