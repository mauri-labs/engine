# Переход зон

Независимый Rust-потребитель Runtime вне родительского workspace: две аддитивные зоны (причал и кафе) с общими локальными именами, перенос охранника с чашкой, снимок и восстановление. После 20 циклов в отчёте один `guard` и одна `cup`. Не опирайтесь на число декоративных сущностей — проверяйте стабильные id и счётчики сценария.

Симуляция пишет JSON на stdout. Metal offscreen preview (`target_probe`) — отдельный шаг: две цели рендера, маски и смена размера, без игрового окна.

## Независимая проверка

Из корня репозитория Engine:

```sh
mkdir -p captures
cargo run --locked --manifest-path examples/zone-trip/Cargo.toml > captures/zone-trip.json
bun qa/zone-trip.mjs captures/zone-trip.json
```

Опционально (нужен соседний `multiplayer-sdk`):

```sh
bun qa/zone-replication.mjs captures/zone-trip.json
bun qa/zone-socket.mjs captures/zone-trip.json
```

Поля снимка: `cycles`, `guards`, `cups`, `bodies`, `entities`, `staleRejected`, `rollback`, `frames` (два кадра: причал, затем кафе). Путь к JSON — относительно корня проекта, вне `target/`.

### frame-report

```sh
mauri call lifetime_report . '{"path":"captures/zone-trip.json"}'
mauri call frame_report . '{"path":"captures/zone-trip.json"}'
```

### Мотор двери и маршрут

```sh
cargo run --locked -p engine-render --example trip_door -- captures/zone-trip.json
```

Из каждого кадра берём положение охранника и проверяем, что он сохранил чашку. Для этой позиции строим испытательный проход. Мотор Rapier поворачивает створку, луч проверяет её положение. Маршрут должен быть закрыт, открыться и снова закрыться. Пример использует отдельный коридор для проверки связи между физикой и навигацией.

### Кадры без окна на Metal

```sh
cargo run --locked -p engine-render --example target_probe -- captures/zone-trip.png captures/zone-trip.json
cargo run --locked -p engine-render --example trip_pose -- captures/zone-trip.json
```

Второй пример использует позиции и идентификаторы из тех же кадров, заменяет примитивы охранника анимированной моделью и сравнивает изображение после отказа, повторной загрузки GLB и возврата на причал.

## Ресурсы рантайма

Зоны несут версионированные ресурсы (`stop_note` и др.). При выгрузке причала его scoped-ресурсы снимаются; после restore и transfer остаются корректные владельцы. Ошибка загрузки второй зоны не портит первую.


## Запуск без физики

`cargo run --locked --manifest-path examples/zone-trip/Cargo.toml --no-default-features` загружает сцены без компонентов физических тел. Переход и перенос предмета сохраняются. Поле `physics` в таком отчёте отсутствует. Сеть и Bun нужны только для дополнительной проверки через локальный WebSocket.
