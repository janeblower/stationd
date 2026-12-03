# yt-resolver

Маленький HTTP-сервис: по запросу вроде «Битлз Yesterday» находит трек в
YouTube Music и отдаёт прямую ссылку на аудиопоток (m4a/AAC), название,
исполнителя и длительность. Колонка потом играет эту ссылку своим плеером.

Внутри пода:

- `resolver` — `python:3.13-slim`; при каждом старте ставит свежие
  `yt-dlp[default]`, `ytmusicapi` и плагин `bgutil-ytdlp-pot-provider`,
  затем запускает `server.py` из ConfigMap. Свой образ и registry не нужны.
- `pot-provider` — сайдкар `brainicism/bgutil-ytdlp-pot-provider`
  (PO-токены для YouTube) на `127.0.0.1:4416`; версия плагина совпадает с
  версией образа (`potProvider.version`).
- initContainer копирует `deno` из `denoland/deno` — yt-dlp решает им
  JS-челленджи YouTube.

## API

`GET /healthz` — без авторизации, `{"ok": true}`.

`GET /resolve?q=<запрос>` с заголовком `Authorization: Bearer <token>`:

```json
{"url": "https://rr3---….googlevideo.com/videoplayback?…",
 "title": "Yesterday (Remastered 2009)", "artist": "The Beatles",
 "duration_s": 126, "expires_at": 1796287289,
 "id": "NrgmdOz227I", "ext": "m4a", "acodec": "mp4a.40.2"}
```

`expires_at` — unix-время, когда googlevideo перестанет отдавать ссылку
(обычно через ~6 ч). Ответ кешируется в памяти и отдаётся из кеша, пока до
истечения больше `resolver.expiryMargin` секунд.

Ошибки: `400` пустой или длинный `q`, `401` неверный токен, `404` ничего не
нашлось, `504` таймаут (`resolver.timeout`), `502` ошибка yt-dlp.

Ссылка `url` привязана к внешнему IP того, кто вызвал `/resolve`:
играть её должен клиент, выходящий в интернет с того же адреса, что и
кластер.

## Подключение к stationd

Навык «Музыка» — [docs/skills/music.md](../../../docs/skills/music.md).
В панели stationd: Подключения → «yt-resolver» → включить, указать адрес
сервиса и токен.

## Установка

Свои значения (хост и Gateway) держите в отдельном файле, например
`my-values.yaml`:

```yaml
route:
  hostnames: [yt.example.com]
  parentRefs:
    - name: my-gateway
      namespace: default
      sectionName: https
```

```sh
helm upgrade --install yt-resolver deploy/helm/yt-resolver \
  -n yt-resolver --create-namespace -f my-values.yaml
```

Listener Gateway должен пускать маршруты из чужих namespace
(`allowedRoutes.namespaces.from: All`).

Токен генерируется при первой установке и сохраняется при обновлениях.
Достать его:

```sh
kubectl -n yt-resolver get secret yt-resolver -o jsonpath='{.data.token}' | base64 -d
```

Свой токен: `--set auth.token=…` или готовый Secret с ключом `token` через
`auth.existingSecret`.

## Обновление

Чарт:

```sh
helm upgrade yt-resolver deploy/helm/yt-resolver -n yt-resolver -f my-values.yaml
```

yt-dlp обновляется сам при каждом рестарте пода. CronJob
`yt-resolver-restart` раз в неделю делает `kubectl rollout restart`
(`restartCronJob.schedule`). Обновить прямо сейчас:

```sh
kubectl -n yt-resolver rollout restart deployment/yt-resolver
```

## Удаление

```sh
helm uninstall yt-resolver -n yt-resolver
kubectl delete namespace yt-resolver
```

## Параметры

Все параметры с комментариями — в `values.yaml`. Главные:

| Параметр | По умолчанию | Что делает |
|---|---|---|
| `route.hostnames` | `[yt.example.com]` | Хосты HTTPRoute |
| `route.parentRefs` | `gateway/https` | Gateway и listener |
| `auth.token` / `auth.existingSecret` | пусто | Свой токен вместо сгенерированного |
| `potProvider.version` | `2.0.2` | Версия сайдкара и плагина |
| `deno.tag` | `debian-2.9.8` | Образ, из которого берётся `deno` |
| `resolver.timeout` | `45` | Таймаут одного запроса, с |
| `resolver.cacheSize` | `256` | Сколько запросов держать в кеше |
| `restartCronJob.enabled` | `true` | Еженедельный рестарт ради свежего yt-dlp |
| `networkPolicy.enabled` | `true` | Входящий трафик только на порт 8080 |
