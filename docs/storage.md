# Хранение состояния игры

Решение от 17 декабря 2026 года · [Архитектура](architecture-decisions.md) · [Переход CLI и MCP на Rust](rust-cli.md)

## Как выбрать хранилище

Игра формирует версионированный документ. Адаптер получает имя слота и строку UTF-8 целиком. Он сохраняет точное содержимое, включая большие целые внутри JSON. Проверку игры, версии и допустимого состояния выполняет загрузчик. Хранилище выбирает приложение при запуске. Обязательной базы у движка нет.

| Сценарий | Адаптер | Где находятся данные |
|---|---|---|
| Тест, короткая сессия | `MemorySlots::default()` или `createMemorySlots(game)` | В объекте текущего процесса или страницы. Данные исчезают вместе с объектом |
| Нативная игра по умолчанию | `FileSlots::new(directory)` | Отдельный каталог игры. Запись через временный файл и переименование |
| Локальная база по выбору | [SqliteSlots::open(path, game)](../crates/persistence/src/sqlite.rs) | Таблица в файле. Только с feature `sqlite` у engine-persistence на нативной цели |
| Внешняя БД | [PostgresSlots::new(client, game)](../adapters/postgres/src/lib.rs) | Отдельный крейт engine-persistence-postgres. Клиент и таблицу по `SCHEMA` подготавливает владелец приложения |
| Небольшие сохранения браузера | [openSaveSlots(game, () => localStorage)](../web/save-slots.js) | Синхронная запись по ключу с префиксом игры. Стандартный выбор веб-плеера |
| Асинхронное хранилище браузера | [await openIndexedDBSlots(game)](../web/indexeddb-slots.mjs) | База для игры внутри origin. После завершения работы владелец вызывает `close()` |

Операции [SlotStore](../crates/persistence/src/slots.rs) и браузерных адаптеров одинаковы по смыслу. `write(slot, text)` заменяет одну запись, `read(slot)` возвращает исходную строку или ошибку, `list()` возвращает отсортированные имена, `remove(slot)` допускает повтор. Имя содержит от 1 до 64 символов `[a-z0-9_-]`. При ошибке записи клиент сообщает об отказе. Автоматического перехода в память и скрытого копирования между хранилищами нет.

### Браузер

```js
import {startGame} from './player.js'
import {openIndexedDBSlots} from './indexeddb-slots.mjs'

const saveKey = 'relay-game'
const slots = await openIndexedDBSlots(saveKey)
try {
  const player = await startGame(canvas, './scene.json', {saveKey, saveSlots: slots})
  try {
    await player.save('checkpoint')
    await player.load('checkpoint')
  } finally {
    player.dispose()
  }
} finally {
  slots.close()
}
```

Игра должна реализовать сохранение и загрузку состояния. Для запуска в памяти передайте готовый `createMemorySlots(saveKey)`. Для localStorage достаточно убрать `saveSlots`. Используйте `await` также для `player.listSaves()` и `player.deleteSave(slot)`. Один и тот же ключ игры нужен при повторном запуске. Origin включает порт. При просмотре на разных портах браузер изолирует данные.

В текущем веб-экспорте Rust-игры [сборщик](../web/build.mjs) добавляет модуль IndexedDB по `MAURI_INDEXEDDB=1`. Флаг разрешает импорт, адаптер выбирает игра. Упрощённый стартовый пример CLI не подключает плеер и сохранения автоматически. Настройки ввода и звука живут отдельно от слотов.

### Нативная игра

```rust
use engine_core::{MemorySlots, SlotStore};

let slots = MemorySlots::default();
slots.write("checkpoint", &text)?;
let restored = slots.read("checkpoint")?;
```

Для подмены хранилища окна передайте `Box::new(slots)` последним аргументом [run_window_with_slots](../crates/viewer/src/native.rs) после game, root, entry и game_id. Обычный `run_window_at` использует файловые сохранения. [Миграция снимка района](../crates/persistence/src/district_state.rs) через DistrictSlots работает поверх любого SlotStore. Она рассчитана на единственного писателя и сохраняет резервную копию.

Сетевой PostgreSQL-адаптер синхронный. Его применяют в доверенном процессе с настроенным соединением. Доступы к общей БД нельзя вшивать в игру. Для распространённого клиента общая база должна быть за серверным API с авторизацией. Работа с удалённой базой вне потока кадра, синхронизация устройств и разрешение конфликтов остаются отдельными задачами.

## Живые районы и передача NPC

В одной транзакции мир меняет сразу несколько районов, владельца NPC и состояние симуляции. [WorldStore](../crates/persistence/src/world_store.rs) хранит весь снимок одного мира под единым номером ревизии. Редактирование отдельных сохранений остаётся в `SlotStore`.

1. `load(world)` возвращает тело и ревизию. Отсутствующий мир соответствует ревизии 0.
2. `commit(world, expected, request, body)` проверяет ревизию, сохраняет снимок и запись о выполненном запросе одной транзакцией. Игровые правила проверяет симулятор до записи.
3. Точный повтор запроса возвращает прежний результат, даже если мир уже продвинулся. Повтор ID с другими данными отклоняется. Для повтора сохраняйте исходный текст JSON целиком.
4. При конфликте `WouldBlock` проигравший перечитывает мир. Решение о новой команде принимает игра. Нельзя автоматически повторять побочные эффекты.

| Среда | Адаптер |
|---|---|
| Rust без БД | `MemoryWorldStore::default()` |
| Локальная SQLite по выбору | [SqliteWorldStore::open](../crates/persistence/src/world_sqlite.rs) с feature `sqlite`. [Схема](../crates/persistence/src/world.sql) общая с JS-тестами |
| Внешний PostgreSQL | [PostgresWorldStore::new](../adapters/postgres/src/world.rs) принимает уже настроенный клиент. Таблицы по `SCHEMA` создаёт владелец сервиса |
| JS и браузер | [createMemoryWorldStore()](../web/gameplay/district-world.mjs) передаётся в [createDistrictStore](../web/gameplay/district-store.mjs). [SQLite-адаптер](../tools/district-sqlite.mjs) нужен для локальных проверок |

```js
import {createMemoryWorldStore} from './web/gameplay/district-world.mjs'
import {createDistrictStore} from './web/gameplay/district-store.mjs'

const store = createMemoryWorldStore()
const simulation = createDistrictStore({store, world: 'harbor'})
```

Граница реализации — один JSON-документ на мир. Записи о повторах пока сохраняют тело каждого запроса. При долгой работе нужен регламент их хранения и ограничение роста истории. В JS ревизия вместе со следующим значением должна помещаться в безопасный целый диапазон. Браузерные IndexedDB и localStorage выше подключены к слотам. Для долговечного многопользовательского мира в браузере необходим отдельный транзакционный адаптер или сервер.

## Файлы проекта

- **Редактирование проекта.** [Rust](../tools/mauri/src/project.rs) удерживает системную блокировку открытого файла `.engine-cache/mauri.lock` через `File::try_lock`. Сам файл остаётся на диске. ОС снимает блокировку при закрытии дескриптора. Удаление файла во время работы может разделить писателей между разными файлами. [Старые JS-команды](../tools/mauri-lock.mjs) временно используют тот же бинарник. Отдельный журнал пакетной записи нужен для восстановления после сбоя. Сохранения игры и БД здесь не участвуют.

## Проверка

- [Миграция и откат](../crates/persistence/tests/district_slots.rs) на памяти, файлах и SQLite. Из корня Engine выполните `cargo test --locked -p engine-persistence --features sqlite`, затем ту же команду без feature.
- [Адаптер PostgreSQL](../adapters/postgres/src/lib.rs) проверяется отдельно. В изолированном кластере задайте `MAURI_TEST_PG` и выполните `cargo test --manifest-path adapters/postgres/Cargo.toml --locked -- --include-ignored`. Интеграционный тест использует временную таблицу.
- [Три браузерных хранилища](../qa/slot-backends.mjs) проверяет `bun qa/slot-backends.mjs`. Для проверки [настоящего плеера](../qa/slot-player.mjs) соберите `MAURI_INDEXEDDB=1 mauri build examples/relay`, затем запустите `bun qa/slot-player.mjs examples/relay/dist`. Проверяются перезагрузка страницы, устаревший запрос, завершение игры при чтении и отказ записи. Эти команды относятся к стенду SDK.
- [Конкуренция и аварийное завершение](../tools/file-transaction.test.mjs) проверяются через `bun test --isolate tools/file-transaction.test.mjs tools/transaction-import.test.mjs qa/tool-hosts.mjs` с собранным mauri.


### Проверки районов

```sh
cargo test --locked -p engine-persistence --features sqlite --test world_interop -- --include-ignored
bun qa/district-adapters.mjs
bun qa/district-store.mjs
bun qa/district-store.mjs
```

[Совместимость JS и Rust](../crates/persistence/tests/world_interop.rs) проверяется на одной временной БД. [Сценарий симулятора](../qa/district-store.mjs) проверяет передачу владельца, восстановление и откат. PostgreSQL проверен на изолированном локальном кластере с временными таблицами.
