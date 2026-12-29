# API панели

По нему работает страница панели, его можно вызывать и из своих программ. Код —
[`crates/panel/src/api.rs`](../stationd/crates/panel/src/api.rs), типы ответов —
[`ui/src/types.ts`](../stationd/ui/src/types.ts).

- Только HTTPS на порту 8080, сертификат самоподписанный. Обычный HTTP получает
  301.
- Запросы и ответы — JSON, тело до 1 МБ.
- Всем методам, кроме GET, нужен заголовок `X-Stationd: 1`.
- Всему, кроме `/` и входа, — cookie, которую ставит вход. Живёт 30 дней,
  смена пароля её отменяет.
- Ключей и паролей в ответах нет. Исключение — пароль точки настройки Wi-Fi.

```sh
P=https://192.168.x.x:8080
curl -k -c jar -H 'X-Stationd: 1' -d "{\"password\": \"$PASSWORD\"}" $P/api/login
curl -k -b jar $P/api/home
```

Ошибка — `{"error": "текст"}`, иногда с `field` (поле формы) или `path` (место в
настройках, `voices[0].model`):

| Код | Когда |
|---|---|
| 401, 403 | Нужно войти; нет `X-Stationd` |
| 404, 413 | Нет такого адреса; запрос слишком большой |
| 409 | Настройки изменились, пока их правили |
| 422 | Неверное значение |
| 502 | Не ответил сервис, к которому обращались |
| 503 | Wi-Fi занят |

## Вход и состояние

| Запрос | Ответ |
|---|---|
| `POST /api/login` `{"password"}` | `{}` и cookie; неверный пароль — 401 через секунду |
| `POST /api/logout` | `{}` |
| `GET /api/home` | `boot`, `version`, `fingerprint` (сертификат); `device {model, title, name, verified}`; `answers {title, provider, own}` — кто отвечает; `alice {state, text}`; `wifi {ssid, quality, ip}` или `null`; `problems[]`; `talks[]` — последние 5 фраз |
| `GET /api/load` | Процессор, память и NPU за 10 минут, точка в 2 с |
| `GET /api/log?kb=256` | `{"log": [строки], "more"}` |
| `GET /api/talks?n=15&before=<id>` | `{"talks": [Turn], "older": id или null}`, новые первыми, `n` до 200 |

`alice.state`: `off`, `connecting`, `ok`, `no_account`, `refused`, `offline`.

`Problem`: `{id, level: "bad" или "warn", text, fix: {title, go} или null}`; `go` —
адрес в странице, `#models/key/openrouter`.

`Turn`: `{id, at, text, answer, ms, outcome, by, error, steps[]}`. `outcome` — `ok`,
`failed`, `cancelled`, `dropped`; `by` — `alice`, `model`, `rule`, `clip`. Шаг:
`{stage, title, at_ms, ms, text, tokens: {in, out, cached}, failed[]}`, `stage` —
`wake`, `hear`, `route`, `model`, `tool`, `voice`.

## Настройки

| Запрос | Ответ |
|---|---|
| `GET /api/config` | `{"revision", "config", "defaults", "secrets"}`: в `config` только отличия от `defaults`, в `secrets` имена сохранённых ключей |
| `POST /api/config` `{"patch", "secrets", "revision", "replace"}` | `{"revision"}` |

`patch` накладывается по [RFC 7386](https://www.rfc-editor.org/rfc/rfc7386): `null`
возвращает умолчание, списки заменяются целиком. С `"replace": true` он и есть
весь новый файл. `revision` обязателен, если в `patch` есть список или стоит
`replace`. `secrets` — `{"providers/openrouter": "ключ"}`, `null` удаляет.
Настройки — в [config.md](config.md); `panel` здесь не меняется.

```sh
curl -k -b jar -H 'X-Stationd: 1' -d '{"patch": {"timezone": "Asia/Omsk"}}' $P/api/config
```

## Модели

| Запрос | Ответ |
|---|---|
| `GET /api/models` | `models[]` с состоянием, `alice`, `providers[]` с балансом и лимитами, `presets[]`, `local {golos, tiny}` |
| `POST /api/models/list` `{"provider" или "preset", "url", "key", "stage", "refresh"}` | `{"models": [Model], "stale"}`; `stage` — `models`, `hearing`, `voices`, `decisions` |
| `POST /api/models/add` `{"provider" или "preset", "url", "key", "model": Model, "first", "unchecked"}` | Спрашивает модель и сохраняет: `{"revision", "said", "ms"}`. `unchecked` — не спрашивать |
| `POST /api/speech/check` `{"route"}` | Распознаёт встроенную запись: `{"text", "expected", "ms"}` |
| `POST /api/speech/preview` `{"route", "text"}` | WAV, текст до 300 знаков |

`route` — строка `hearing[]` или `voices[]` из настроек. `Model`: `{id, name,
context, price_in, price_out, wire, extra, voices[], hint, recommended}`, цены в
долларах за миллион токенов; обязателен только `id`.

## Навыки

| Запрос | Ответ |
|---|---|
| `GET /api/integrations` | `integrations[]`: папка, её поля, значения, навыки, инструменты и состояние (`ok`, `setup`, `down`, `error`); `routes[]` |
| `POST /api/integrations/check` `{"id", "values", "secrets"}` | `{"ok", "text", "tools"}`; значения можно дать несохранённые |
| `POST /api/integrations/options` `{"id", "field", "query", "values", "secrets"}` | `{"options": [{value, title, hint}]}` |
| `GET /api/integrations/files?id=` | `{"id", "source", "files": {имя: текст}}`; `source` — `builtin`, `user`, `override` |
| `POST /api/integrations/files` `{"id", "files"}` | `{}` или 422 с `errors: [{file, line, error}]`. Файл `null` удаляется, `"files": null` удаляет вашу папку |
| `POST /api/integrations/try` `{"id", "tool", "args", "files"}` | `{"result" или "error", "logs", "ms", "file", "line"}`; на колонке ничего не происходит, но запросы в сеть и в Home Assistant настоящие |

## Wi-Fi

| Запрос | Ответ |
|---|---|
| `GET /api/wifi` | `state {mode, note, seen}`, `status`, `signal`, `quality`, `networks[]`, `setup {ssid, password, address}` |
| `POST /api/wifi/scan` | `{"seen": [сети]}` |
| `POST /api/wifi/change` | `{}`; чем кончилось — в `state.note` |
| `POST /api/wifi/setup` | Поднять или убрать точку настройки |

`change`: `{"action": "save", "ssid", "password", "id", "priority", "connect"}`,
`{"action": "connect", "id"}` или `{"action": "remove", "id"}`. Если новая сеть за
минуту не дала адреса, возвращаются прежние.
