# Узел на VPS: что сделать по шагам

Составлено 2026-12-30. Справка по настройкам — в [deploy/README.md](../deploy/README.md).

**Результат:** работающий узел и одна строка в его логе вида `Client setting: VIDEOCALLS_BOOTSTRAP=…` — это адрес узла, его нужно прислать в чат.

Всё ниже выполняется на сервере через SSH, если не сказано иное. Команды проверялись локально, в том числе запуск через `docker compose`; сам путь «свежий сервер → работающий узел» ещё никто не проходил.

## 0. Что понадобится

- Сервер с Ubuntu или Debian, постоянным публичным IP и доступом с `sudo`.
- Один порт на выбор, **TCP и UDP**: по умолчанию **8443**. Он должен быть свободен на сервере и открыт в фаерволе хостинга (security group, cloud firewall). Другой порт задаётся одной строкой в шаге 3.
- Домен по желанию. С доменом адрес узла не изменится при переезде на другой сервер.

Порт 443 узел не занимает. Плата за это: в сетях, где открыты только 80 и 443 (некоторые корпоративные и гостевые), клиент через другой порт не подключится. Дома и в мобильных сетях работает любой порт.

## 1. Подготовить код у себя

Изменения должны быть в репозитории — на сервер попадёт только то, что запушено.

```bash
git status                      # проверить, что всё закоммичено
git push origin feature/CORE-0008
```

`examples/_cleanup_stranger.rs` — временный файл, в репозиторий его не брать.

## 2. Порт и Docker

В примерах порт `8443`; если берёте другой — подставляйте свой.

```bash
sudo apt update && sudo apt upgrade -y
ss -ltnup | grep ':8443'        # должно быть пусто: иначе порт занят другой службой
```

Если порт занят — просто выберите другой, больше ничего менять не придётся.

Docker и плагин Compose v2 ставятся по [официальной инструкции](https://docs.docker.com/engine/install/). Проверка:

```bash
docker compose version         # пример: Docker Compose version v2.29.7
```

Фаервол на самом сервере (если пользуетесь `ufw`):

```bash
sudo ufw allow OpenSSH
sudo ufw allow 8443/tcp
sudo ufw allow 8443/udp
sudo ufw enable
```

## 3. Собрать и запустить узел

```bash
git clone <адрес репозитория> videocalls
cd videocalls
git checkout feature/CORE-0008
cd deploy
```

Запишите настройки в файл `deploy/.env` — compose читает его при каждой команде, так что задавать их заново не придётся. Подставьте своё:

```bash
# С доменом (запись A должна указывать на IP сервера):
echo 'NODE_PUBLIC_HOST=node.example.com' > .env

# Или с адресом без домена:
echo 'NODE_PUBLIC_HOST=203.0.113.10' > .env

# Другой порт вместо 8443 — необязательно:
echo 'NODE_PORT=9443' >> .env
```

Собрать и запустить (первая сборка долгая: внутри контейнера компилируется Rust):

```bash
docker compose up -d --build
docker compose logs node | grep -E 'Node PeerId|Client setting|Listening|Public address|WARN'
```

Ожидаемый вывод:

```
Node PeerId: 12D3KooW…
INFO … 📡 Public address: /dns4/node.example.com/tcp/8443
INFO … 📡 Listening on /ip4/0.0.0.0/tcp/8443
INFO … 📡 Listening on /ip4/0.0.0.0/udp/8443/quic-v1
Client setting: VIDEOCALLS_BOOTSTRAP=/dns4/node.example.com/tcp/8443/p2p/12D3KooW…
```

Строки `WARN libp2p_kad … Failed to trigger bootstrap: No known peers` в начале — норма: у самого узла нет вышестоящих узлов.

## 4. Проверить

На сервере:

```bash
docker compose ps                # STATUS: Up
ss -ltnup | grep ':8443'         # теперь здесь порт узла
```

С домашнего компьютера — что порт доступен снаружи:

```bash
nc -vz node.example.com 8443     # expected: succeeded
```

И что через узел можно войти в сеть (CLI-клиент из локальной сборки, данные во временном каталоге):

```bash
VIDEOCALLS_STORAGE_PATH=/tmp/vc-check \
VIDEOCALLS_BOOTSTRAP='<строка Client setting без VIDEOCALLS_BOOTSTRAP=>' \
./target/debug/videocalls
```

Ожидаемо: `✅ Connected to 12D3KooW…`, `🌍 In the network; reachable through a relay`, затем `🔌 Relay reservation accepted`. Это и есть проверка relay снаружи: клиент домашней сети получил канал через узел.

## 5. Подключить клиенты

Адрес этого узла вписан в приложение (`BUILT_IN_ADDRESSES` в `src/network/bootstrap.rs`), и свежая сборка подключается к нему сама. Переменная окружения нужна, чтобы указать другой узел или запустить сборку, сделанную до того, как адрес появился в коде:

```bash
VIDEOCALLS_BOOTSTRAP='<адрес узла>' npm run tauri:dev
VIDEOCALLS_BOOTSTRAP='<адрес узла>' ./videocalls-app
```

При запуске нового узла или переезде на другой адрес **пришлите в чат строку `Client setting: …`** — она будет вписана в `BUILT_IN_ADDRESSES` (`src/network/bootstrap.rs`), иначе сборки для друзей останутся на старом адресе.

## 6. Финальная проверка этапа

Два устройства в разных сетях, например телефон в раздаче и компьютер дома:

1. На обоих приложение видит узел: `🌍 In the network; reachable through a relay`.
2. Добавить контакт по Peer ID на одном, нажать «Search DHT»: `Found in the DHT, connecting…`.
3. Сообщение доходит в обе стороны, статус меняется на «прочитано».
4. Файл передаётся, звонок устанавливается.

Если устройство показывает `Online — not reachable through a relay`, relay для него не сработал — пришлите лог этого клиента. Если клиент вообще не подключается из какой-то сети — возможно, она пропускает только 443: тогда узел можно перенести на 443 (см. шаг 7).

## 7. Эксплуатация

| Задача | Как |
|--------|-----|
| Лог | `docker compose logs -f node` |
| Перезапустить | `docker compose restart node` — клиенты переподключаются сами за несколько секунд |
| Обновить | `git pull && docker compose up -d --build` |
| Остановить | `docker compose down` (`down -v` удалит и данные) |
| Сменить адрес | поправить `deploy/.env`, затем `docker compose up -d` |
| Сменить порт | вписать другой `NODE_PORT` в `deploy/.env`, открыть его в фаерволе, затем `docker compose up -d` |
| Резервная копия | см. ниже |

Резервная копия — только `identity.key` узла и записи DHT (том `node-data`):

```bash
sudo tar czf ~/node-data.tgz -C "$(docker volume inspect -f '{{.Mountpoint}}' deploy_node-data)" .
```

Имя тома проверьте через `docker volume ls`: оно начинается с имени каталога, из которого запускался compose (`deploy_node-data`, если это был `deploy/`).

`identity.key` задаёт `PeerId` узла, а он — часть адреса, прописанного у всех клиентов. Потеря ключа означает новый адрес узла. Записи DHT терять не страшно: клиенты обновляют их каждый час.

Порт ниже 1024 (например, 443) привилегированный: для него раскомментируйте `cap_add` в `deploy/docker-compose.yml`.

## Если что-то не так

| Симптом | Причина и что делать |
|---------|----------------------|
| `required variable NODE_PUBLIC_HOST is missing` | нет `deploy/.env` или он не в том каталоге — команда запущена не из `deploy/` |
| `WARN … NODE_PUBLIC_HOST is not set` | переменная не дошла до контейнера: `docker compose up -d` заново после правки `.env` |
| `address already in use` при старте | порт занят — впишите другой `NODE_PORT` в `.env` и выполните `docker compose up -d` |
| Сборка обрывается, контейнер перезапускается | `docker compose logs node`; пришлите последние 50 строк |
| `nc` не соединяется | порт закрыт в фаерволе хостинга или в `ufw` |
| Клиент висит на `Connecting…` | адрес в `VIDEOCALLS_BOOTSTRAP` не совпадает со строкой `Client setting`, либо порт узла закрыт для клиента |
| Клиент `Online — not reachable through a relay` | не дошёл `NODE_PUBLIC_HOST`, либо домен или IP в нём недоступны оттуда, где клиент |

## Что видно узлу

Узел видит IP-адреса клиентов и то, кто с кем соединён через relay. Содержимое сообщений и файлов он прочитать не может: они шифруются между клиентами.

## Без Docker

На сервере нужны Rust и `build-essential`. Собрать можно и у себя под Linux, а на сервер перенести один файл `videocalls-node`:

```bash
cargo build --release --bin videocalls-node
sudo useradd --system --home-dir /var/lib/videocalls-node videocalls-node
sudo install -o videocalls-node -m 0755 target/release/videocalls-node /usr/local/bin/
```

Запуск:

```bash
sudo -u videocalls-node NODE_DATA_DIR=/var/lib/videocalls-node \
  NODE_PUBLIC_HOST=node.example.com NODE_PORT=8443 videocalls-node
```

Для порта ниже 1025 бинарнику нужно право его занять: `sudo setcap 'cap_net_bind_service=+ep' /usr/local/bin/videocalls-node`.

Чтобы узел переживал перезапуск сервера, нужен unit в `systemd` — скажите, если пойдёте этим путём, подготовлю.
