# Сборка дистрибутива

Из исходного SDK можно собрать исходный ZIP и четыре самостоятельные браузерные игры. `engine-sdk-puzzle-web.zip` содержит оба уровня головоломки, `engine-sdk-arcade-web.zip` — Orbit Breaker. В `engine-sdk-relay-web.zip` упакована «Маячная почта» с тремя уровнями, авторским HUD и слотами сохранений. `engine-sdk-switchpost-web.zip` содержит 3D-игру с двумя персонажами, переходами анимаций, составными препятствиями и поиском пути. В каждом игровом архиве `index.html` лежит в корне. Для запуска достаточно раздать распакованные файлы статическим HTTP-сервером с MIME-типом `application/wasm` для файлов `.wasm`. WebGPU требует HTTPS или localhost. Браузер с поддержкой WebGL2 может использовать соответствующий режим движка.

## Сборка

Нужны Python 3.9+, rustup со stable Rust, документацией стандартной библиотеки, целью WebAssembly и CLI wasm-bindgen той же версии, что в шаблоне игры. `qa/package.py` собирает игры через нативный бинарник `mauri` (`mauri build`), не через Node CLI. Node с npm нужен только для опциональных JS-проверок в checkout. Для примеров Blender не требуется. Из корня SDK выполните

```sh
rustup toolchain install stable
rustup +stable target add wasm32-unknown-unknown
rustup +stable component add rust-docs
cargo +stable install --locked wasm-bindgen-cli --version 0.2.108
cargo +stable build --locked --release --manifest-path tools/mauri/Cargo.toml
export PATH="$PWD/tools/mauri/target/release:$PATH"
export MAURI_SDK="$PWD"
python3 qa/package.py all --out dist/release
```

Команда `source` вместо `all` собирает только исходный SDK и требует только Python. Команды `puzzle`, `arcade`, `relay`, `switchpost` и `blank` пересобирают указанную игру из Cargo-проекта через Rust `mauri`. Переменная `WASM_BINDGEN` позволяет задать путь к установленному CLI. Для размещения сборочного кэша на отдельном диске задайте `CARGO_TARGET_DIR`.

## Состав и проверка

Для каждого ZIP создается соседний файл `.sha256`. Проверить его можно из каталога выпуска командой `shasum -a 256 -c *.sha256` или `sha256sum -c *.sha256`. Записи ZIP имеют фиксированное время, порядок и режим доступа. Сборщик заменяет пути checkout и Cargo registry в собираемом Wasm. Для сравнения двоичных результатов используйте один и тот же абсолютный путь сборки: `python3 qa/package.py all --build-root /tmp/sdk-release --out dist/release`. Помощник копирует исходники в пустой каталог фиксированного имени, устанавливает зависимости, собирает архивы и удаляет временную копию. Cargo учитывает физический путь внешнего path-крейта при формировании идентификаторов, что может менять порядок функций в Wasm с тем же поведением. Зафиксируйте Rust, wasm-bindgen, Node, Python/zlib, Cargo home, путь к target, lock-файлы, настройки Cargo и исходники. Версия stable может меняться между выпусками. Веб-архив не требует установки среды разработки на стороне игрока.

Исходный архив включает Rust и JS, lock-файлы, примеры, тесты, результаты QA и скрипты сборки. Зависимости Rust и npm восстанавливаются из lock-файлов. Установленные пакеты npm, исполняемые файлы Godot/Unity/Blender, кэши редакторов и локальные каталоги сборки в архив не входят. Авторский CLI и MCP — только бинарник `mauri`. Node и Python в архиве — для QA и упаковки, не для повседневного авторства. Команды для запуска новой игры и подключения MCP приведены в [руководстве по инструментам](../tools/README.md).

В каждом игровом ZIP находятся MIT-лицензия SDK и его оригинальных примеров, индекс зависимостей двух Wasm-модулей `licenses/index.json`, полные тексты лицензий, уведомления правообладателей и сведения установленной версии стандартной библиотеки Rust. Сборщик получает граф зависимостей отдельно для игры и для WebAssembly-рендерера, включая зависимости сборки и процедурные макросы. Совпадающие тексты хранятся один раз. Для crates, опубликовавших ссылки вместо текстов, в `qa/package-licenses/sources.json` указаны исходные URL и SHA-256 локальных копий. Контрольная модель Fox скачивается только в тестах рендерера. Собственные ассеты сторонней игры требуют атрибуций и лицензий их авторов.

Для автоматической проверки всех пяти ZIP выполните `python3 qa/package-check.py dist/release --play`. Проверка сверяет контрольные суммы архивов и текстов лицензий, запускает распакованные сборки в локальном Chrome/Chromium и воспроизводит победу в головоломке, попадание мячом в блок, прохождение уровня «Маячной почты» и переход дежурных между постами в Switchpost. Путь к браузеру можно передать через `CHROME_PATH`. Без `--play` для проверки достаточно Python.

После распаковки исходного ZIP в новый каталог можно проверить основной сценарий

```sh
cd engine-sdk
cargo +stable build --locked --release --manifest-path tools/mauri/Cargo.toml
export PATH="$PWD/tools/mauri/target/release:$PATH"
export MAURI_SDK="$PWD"
cargo +stable test --locked -p engine-core -p engine-games
mauri new-rust ../my-game
mauri build ../my-game
python3 qa/package.py arcade --out ../artifacts
```

`mauri new` создаёт 2D-проект; для Rust/3D используйте `new-rust`. Опциональные Node-тесты: `bun install --cwd tools --frozen-lockfile`, затем скрипты в `qa/` и `tools/*.test.mjs` с `import {nativeBinary} from './fixtures/mauri.mjs'`.

После распаковки игрового ZIP запустите из его каталога `python3 -m http.server 8000`, откройте `http://localhost:8000/` и проверьте движение и взаимодействие. Публиковать надо всё содержимое игрового ZIP, включая каталог лицензий.
