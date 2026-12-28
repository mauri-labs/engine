# 3D Engine SDK

[Карта движка и архитектурные решения](docs/architecture-decisions.md) · [Где используется SQLite](docs/architecture-decisions.md#где-используется-sqlite)

Самостоятельный SDK для небольших 3D-игр на Rust. Веб-сборка открывается со статического HTTP-сервера. Автор игры задаёт сцену в JSON, пишет правила на Rust и проверяет игру в обычном браузере или через MCP. Проект содержит четыре законченных примера с разными правилами и пустой шаблон.

## Игровые механики и NPC

[План 1–22](docs/gameplay-roadmap.md) · [Проверенные сценарии и ограничения](docs/gameplay-results.md) · [Операции для агента](tools/README.md#gameplay-modules-and-npc-diagnostics)

Для проверки навигации двух работников, владения предметом и решения IK запустите `cargo run --locked -p engine-core --example cafe_shift`. В примере используются открытый Runtime и отдельный крейт mauri-gameplay. Команда `bash qa/check-gameplay.sh` также готовит две автономные веб-игры и справочник по выбранным модулям.

Создайте проект командой `mauri call starter . '{"name":"rts","out":"my-outpost"}'`. В каталоге my-outpost откройте index.html. Исходная точка входа для правок находится в main.mjs. Список вариантов доступен через `mauri call starter . '{}'` и одноимённую операцию MCP.

Команда `bash qa/check-continuation.sh` собирает «Медный перевал», «Дальний причал», 12 стартовых проектов и 47 модулей с типами. Нужны Bun 1.5.0, Rust stable с wasm32-unknown-unknown, зависимости tools и Chrome. Это стенд QA, не авторский CLI. [Порядок запуска локального конвоя и границы проверки](docs/gameplay-results.md).

## Запустить игру

Авторский CLI и MCP — только бинарник `mauri`. Соберите его из корня SDK или положите готовый в PATH. Для веб-экспорта нужны Rust stable, цель wasm32 и CLI wasm-bindgen той же версии, что в lock-файле. Задайте `MAURI_SDK` абсолютным путём к этому клону, если бинарник лежит вне checkout.

```sh
cargo +stable build --locked --release --manifest-path tools/mauri/Cargo.toml
export PATH="$PWD/tools/mauri/target/release:$PATH"
export MAURI_SDK="$PWD"
rustup target add --toolchain stable wasm32-unknown-unknown
cargo +stable install --locked wasm-bindgen-cli --version 0.2.108
mauri run examples/arcade
```

Откройте адрес, который напечатает CLI. В **Orbit Breaker** нажмите пробел для подачи, двигайте платформу стрелками влево и вправо. В **головоломке** передвиньте ящики на плиты стрелками и перейдите на второй уровень. Для неё подставьте `examples/puzzle` вместо `examples/arcade`. Escape открывает меню, R перезапускает текущий уровень.

Игра [Маячная почта](examples/relay/README.md) показывает три уровня, вложенные сцены, префабы, авторский интерфейс и загрузку прогресса. Запуск: `mauri run examples/relay`. [Реестр паритета Unity и Godot](docs/feature-parity.md) хранит статус каждой группы возможностей и результаты приёмки.

В [Дворе обсерватории](examples/switchpost/README.md) два инженера переносят объективы между телескопами. Закройте проход во время доставки, чтобы увидеть, как NPC обходят верстаки с составными коллайдерами. Крупный план показывает переходы между ожиданием, ходьбой и жестом. Запуск: `mauri run examples/switchpost`.

## Создать свою игру

`mauri new-rust` создаёт Rust/3D-проект. Команда `mauri new` — отдельный 2D-шаблон (JS/TS), не замена `new-rust`.

```sh
export MAURI_SDK="$PWD"
mauri new-rust ../my-game
mauri call game_test ../my-game
mauri run ../my-game
```

Измените `../my-game/src/logic.rs` и `scene.json`, затем пересоберите. Команда `mauri build ../my-game` создаёт готовую для размещения папку `dist`. Команда `mauri native ../my-game` открывает эту же игру в нативном окне. Для импорта .blend укажите локальный Blender через переменную BLENDER. Node.js нужен только для опциональных проверок в `qa/` и `tools/*.test.mjs` (`import {nativeBinary} from './fixtures/mauri.mjs'` или `MAURI_BIN`), не для повседневного CLI или MCP.

| Раздел | Что в нём есть |
|---|---|
| [Создание игр, CLI и MCP](tools/README.md) | Новый проект, импорт, команды агента, изменение кода и воспроизводимый ввод |
| [API Rust](crates/core/README.md) | Владение объектами, иерархия, физика, персонаж, события, правила игры и фиксированный шаг |
| [Интерфейс платформы](docs/api.md) | Вызовы браузерного и нативного рантайма, ресурсы, управление и сохранения |
| [Префабы](docs/prefabs.md) · [Авторский UI](docs/ui.md) · [Сохранения](docs/saves.md) | Композиция сцен, runtime-экземпляры, интерфейс на данных, слоты и миграции |
| [Анимация](docs/animation.md) · [Навигация NPC](docs/navigation.md) | Состояния, переходы, смешивание скелетных поз, поиск пути и обход препятствий |
| [Графика и поддержка glTF](docs/rendering.md) | Материалы, свет, скиннинг, ограничения, тесты пикселей |
| [Создание сцен ИИ-агентом](docs/agent-authoring.md) | Доступные команды, операции над сценой и план проверок |
| [Модели Sculta](docs/sculta.md) | Установка, импорт рецепта, превью и замеры |
| [Сравнение движков и миров](docs/comparison.md) | Выводы исследований, измерения и связь с этапами SDK |
| [План развития](docs/roadmap.md) | Этапы от диагностики до независимой сборки района и критерии приёмки |
| [Библиотеки Rust](docs/rust-reuse.md) | Что используем, что проверить отдельно и какие механизмы остаются в SDK |
| [Измерения](docs/benchmarks.md) | Условия, команды, исходные данные и ограничения сравнения |
| [Платформы](docs/platforms.md) | Что можно запустить и что ещё нужно проверить на устройствах |
| [Дистрибутив](docs/distribution.md) | Сборка архивов и сторонние лицензии |

Исходный код SDK распространяется по [лицензии MIT](LICENSE). В состав входят независимые зависимости со своими лицензиями.
