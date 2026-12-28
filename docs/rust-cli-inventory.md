# Инвентарь CLI / MCP (миграция на mauri)

План — [rust-cli.md](rust-cli.md). Каталог схем — [tools/mauri/catalog.json](../tools/mauri/catalog.json) (**45** имён). Диспетчер — [operations.rs](../tools/mauri/src/operations.rs). Каталог описывает доступные вызовы. [Паритет SDK](feature-parity.md) учитывает глубину реализации по платформам. Это отдельная оценка.

## Синтаксис

Первичный вызов той же операции, что MCP:

```sh
mauri call <name> DIR JSON
```

Примеры: `mauri call project_2d ../harbor '{"op":"inspect"}'`, `mauri call game_route ../game '{"steps":[…]}'`. Список схем — `mauri tools`. MCP — `mauri mcp DIR` ([mcp.rs](../tools/mauri/src/mcp.rs)). Удобные обёртки (`new`, `validate`, `build`, `run`, `serve`, `project2d`, `info`, …) в [main.rs](../tools/mauri/src/main.rs) сводятся к тем же `session`/`dispatch`.

## Как проверяется контракт

| Проверка | Что подтверждает | Что не подтверждает |
|---|---|---|
| [qa/mauri-catalog.py](../qa/mauri-catalog.py) | `catalog.json` ≡ `mauri tools` ≡ MCP `tools/list`; одинаковые отказы на невалидные args через `call` и MCP (пустой PATH) | Поведение на реальных ассетах, Chrome, Cargo, LOD, покрытие всех вариантов параметров |
| [qa/mauri-pairs.py](../qa/mauri-pairs.py) | Два отдельных проекта и пустой PATH. Сопоставляются JSON, сообщения об ошибках и байты файлов для 23 инструментов | Положительные ветки всех операций, сравнение с прежним хостом и проверка на других ОС |
| [qa/standalone-release.py](../qa/standalone-release.py) | Копия бинарника: `new`→`validate`→`build`, MCP apply/undo, `serve` dist, без инструментов в PATH | Все 45 операций, 3D/import/route, кросс-платформа |
| [tests/standalone.rs](../tools/mauri/tests/standalone.rs), [recovery.rs](../tools/mauri/tests/recovery.rs), [interrupt.rs](../tools/mauri/tests/interrupt.rs) | Автономный 2D-цикл и журнал транзакций | Полный набор успешных вызовов по каждой операции |
| [feature-parity.md](feature-parity.md) | Возможности **игрового SDK** относительно Unity/Godot | Перенос CLI/MCP |

## Карта 45 → Rust

| Группа | MCP | Модуль |
|---|---|---|
| Стартеры / gameplay | `starter` · `gameplay` | [starter.rs](../tools/mauri/src/starter.rs) · [trusted.rs](../tools/mauri/src/trusted.rs) |
| 2D-проект | `project_2d` | [scaffold](../tools/mauri/src/scaffold.rs) · [edit](../tools/mauri/src/edit.rs) · [batch](../tools/mauri/src/batch.rs) · [content](../tools/mauri/src/content.rs) · [registry](../tools/mauri/src/registry.rs) · [build](../tools/mauri/src/build.rs); `run`/`snapshot`/`preview`/`stop_preview` — [browser](../tools/mauri/src/browser.rs) · [preview](../tools/mauri/src/preview.rs) через `session` |
| 2D-контент | `sprite_atlas` · `tile_map` · `game_2d` · `asset_links2d` | [atlas.rs](../tools/mauri/src/atlas.rs) · [tilemap.rs](../tools/mauri/src/tilemap.rs) · [raw2.rs](../tools/mauri/src/raw2.rs) · [links.rs](../tools/mauri/src/links.rs) |
| Сцены 3D | `scene_schema` · `scene_inspect` · `scene_apply` · `scene_undo` · `scene_batch` | [author3.rs](../tools/mauri/src/author3.rs) |
| Планировка | `room_layout` · `building_layout` | [layout.rs](../tools/mauri/src/layout.rs) |
| Проект / файлы / jobs | `project_info` · `project_new` · `project_recover` · `read_file` · `write_file` · `job_start` · `job_status` · `job_cancel` | [operations.rs](../tools/mauri/src/operations.rs) · [rust_new.rs](../tools/mauri/src/rust_new.rs) · [transaction.rs](../tools/mauri/src/transaction.rs) · [jobs.rs](../tools/mauri/src/jobs.rs) |
| Наборы GLB, одежда и клипы | `asset_kit` | [Рецепты](asset-kit.md) · [Проверка CLI и MCP](../qa/mauri_check_kit.py) |
| Эскиз и модель | `asset_landmarks` | [landmarks.rs](../tools/mauri/src/landmarks.rs) · [Пример](sculta.md#ориентиры-на-эскизе) |
| Ассеты / отчёты | `asset_import` · `asset_links` · `asset_pack_skinned` · `asset_pack_rigid` · `frame_report` · `lifetime_report` | [import.rs](../tools/mauri/src/import.rs) · [links.rs](../tools/mauri/src/links.rs) · [outfit.rs](../tools/mauri/src/outfit.rs) · [reports.rs](../tools/mauri/src/reports.rs) |
| Сборка / UI / native | `game_build` · `game_test` · `game_revision` · `ui_snapshot` · `game_native_capture` | [rust_export.rs](../tools/mauri/src/rust_export.rs) · [rust_wasm.rs](../tools/mauri/src/rust_wasm.rs) · [ui_snapshot.rs](../tools/mauri/src/ui_snapshot.rs) · [native.rs](../tools/mauri/src/native.rs) |
| Preview-сессия | `game_run` · `game_input` · `game_step` · `game_scene` · `game_inspect` · `game_capture` · `game_camera` · `game_district` · `game_stop` | [browser.rs](../tools/mauri/src/browser.rs) (+ [cdp.rs](../tools/mauri/src/cdp.rs)) |
| Маршруты | `game_route` · `game_compare` | [route.rs](../tools/mauri/src/route.rs) · [compare.rs](../tools/mauri/src/compare.rs) |

При правке 3D-сцен [проверяются значения компонентов и ресурсов](../tools/mauri/src/scene_values.rs).
Доступно подмножество JSON Schema с типами, перечислениями, константами, границами чисел,
длинами строк и массивов, вложенными свойствами и обязательными ключами. Неподдерживаемые
ключевые слова в применяемой схеме вызывают ошибку до записи.

## `project_2d` ops

Каталог: `create` · `validate` · `inspect` · `apply` · `undo` · `import` · `build` · `batch` · `registry` · `run` · `snapshot` · `preview` · `stop_preview`. В `dispatch` напрямую — первые девять; `run`/`snapshot` сначала `build`, затем Chrome; `preview`/`stop_preview` держат loopback-сервер в сессии MCP/`call`.

## CLI без одноимённого MCP

| CLI | Модуль | Назначение |
|---|---|---|
| `watch2d DIR [--interval-ms N]` | [watch.rs](../tools/mauri/src/watch.rs) | Опрос источников, `project_2d` `build`, JSON Lines; `interval_ms > 0`, coalesce 50 ms |
| `compose DIR [scene.json]` | [scene3.rs](../tools/mauri/src/scene3.rs) | Раскрытие префабов в stdout под lock |
| `serve` / `run` | [preview.rs](../tools/mauri/src/preview.rs) | Раздача / сборка+раздача dist на loopback |
| `tools` · `mcp` · `call` · `help` | [main.rs](../tools/mauri/src/main.rs) · [mcp.rs](../tools/mauri/src/mcp.rs) | Схемы, stdio MCP, универсальный вызов |

## MCP resources

[mcp.rs](../tools/mauri/src/mcp.rs): `resources/list` · `resources/read`. Шаблоны пусты. Лимит строки JSON-RPC — 4 MiB.

| URI | Содержимое |
|---|---|
| `engine://schema/scene` | `scene_schema` |
| `engine://project/<path>` | `read_file` по белому списку из `project_info` |

## Лимиты (из кода)

| Операция | Ограничение |
|---|---|
| `game_2d` | ≤512 actions; entry только `.mjs`/`.ts` (ASCII `./-_`); `micro` — узкий граф (`tap`/`canvas`/`commands` или каталог entry); повторный экспорт вне `dist/` запрещён, если файл уже есть |
| `game_route` | 1…512 steps; `width`/`height` 1…4096 (умолч. 960×540); walk `path` 2…4096 точек; `renderer=native` — без `trace`, `distances`, `district`, `includeUI` |
| `asset_import` | `.glb`/`.gltf`/`.sculta`/`.blend`; `preview` только для `.sculta`; [LOD](../tools/mauri/src/lod.rs) для жёстких непрозрачных моделей. Коэффициент задаёт цель, границы сетки ограничивают упрощение |
| `room_layout` / walk search | `limit` 1…5000 |
| `scene_inspect` area | `limit` 1…500 (схема каталога) |
| `read_file` / `write_file` / resources | белые пути; дерево ≤64 уровней; ≤50 000 файлов в списке |
| `project_*` writers | отказ при незакрытом `.engine-cache/file-transaction.journal` → `project_recover` |

[Игровые правила](../qa/mauri-gameplay.mjs) сверены для 17 операций. [Упаковка Surveyor](../qa/mauri-outfit.mjs) проверяет шесть клипов, совместимость скелетов и независимые цвета. Для межфайловой сборки частей требуются совпадающие таблицы материалов, изображений и привязок. Неиспользуемые данные буфера могут остаться в GLB.

## Запуск из тестов

Для CLI и MCP используется один бинарник Rust. Путь к нему можно указать через `MAURI_BIN`. В репозитории есть клиенты для [JS](../tools/fixtures/mauri.mjs), [Python](../qa/mauri_binary.py) и [Bash](../qa/mauri-env.sh). Они используются только в разработке SDK. Инструменты с состоянием, включая управление браузером и фоновые задачи, вызывают в одной сессии MCP.

Проверки включают [перенос ассетов](../qa/zone-assets.test.mjs), [блокировки и конфликт записи](../qa/tool-hosts.mjs) и [упаковку отдельного файла](../qa/mauri-release-check.py). Отдельные JS-библиотеки остаются для внутренних проверок и задач обработки данных.
