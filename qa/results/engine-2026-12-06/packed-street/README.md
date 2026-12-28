# Сборка двух частей Surveyor

В Chrome на Apple M3 Pro сравнили новый GLB с [раздельными частями](../street/README.md) на том же маршруте. В каждом из шести прогонов видны 100 человек на итоговом кадре. PNG совпали побайтно с соответствующими эталонами. На каждом из 720 измеренных кадров совпадают число треугольников и объём передачи матриц. Число команд уменьшилось во всех кадрах.

| API | Политика | Команды в конце до → после | CPU submit p95, мс до → после |
|---|---|---:|---:|
| WebGPU | full | 403 → 203 | 3,50 → 2,40 |
| WebGPU | cadence | 403 → 203 | 2,80 → 2,20 |
| WebGPU | cadence-and-shadows | 217 → 110 | 2,80 → 2,30 |
| WebGL2 | full | 403 → 203 | 4,50 → 3,60 |
| WebGL2 | cadence | 403 → 203 | 4,50 → 3,80 |
| WebGL2 | cadence-and-shadows | 217 → 110 | 4,00 → 3,30 |

Время ориентировочное, на сочетание был один запуск. Это проверка заранее собранного комплекта с единым материалом. Смена одежды в движении и сложные многослойные модели требуют отдельных испытаний. Строгое сравнение PNG и хешей рассчитано на ту же сборку Viewer и графическое окружение.

Из корня Engine для нового прогона задайте DIST с Viewer ревизии 6ab9924.

```sh
out=$(mktemp -d)
for api in webgpu webgl2; do
  DG_STREET=1 DG_GPU_TIME=1 DG_PACK_SURVEYOR=1 bun qa/crowd-bench.mjs "$DIST" "$out" "$api" 120 100
done
bun qa/packed-street.mjs "$out"
```

Повторная проверка сохранённых данных

```sh
d=qa/results/engine-2026-12-06/packed-street
out=$(mktemp -d)
cp "$d"/*.png "$out/"
for f in "$d"/*.json.gz; do gzip -dc "$f" > "$out/$(basename "$f" .gz)"; done
bun qa/packed-street.mjs "$out"
```
