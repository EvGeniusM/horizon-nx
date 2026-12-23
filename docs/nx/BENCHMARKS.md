# Измерения на Switch Lite

До изменения кода запиши вопрос, сцену, контрольную сборку, один изменяемый фактор, критерий успеха и поведение,
которое должно сохраниться. Сначала воспроизведи симптом. Для скорости самой игры первым измеряй вариант без
исследуемого мода. Для исправления потери данных сначала воспроизведи потерю на тестовой копии.

| Среда | Что можно заключить |
|---|---|
| ПК | Корректность, объём работы, число вызовов. Снижение счётчика требует отдельной проверки времени кадра |
| Ryujinx | Запуск NRO, профиль, маршрут, логи и воспроизведение ошибки. Храни результаты эмулятора отдельно |
| Lite, пилот | Пригодность маршрута и кандидаты для следующего опыта. Не включай в парное сравнение |
| Lite, серия | Стоимость изменения для указанной сцены, комплекта и профиля частот |

Сохрани ревизии и SHA-256 игры, среды и пакетов, параметры сборки, исходный мир, версию сценария, ID запуска,
реальные частоты CPU/GPU/RAM под нагрузкой, режим, дальности, масштаб, VSync и лимит FPS.
Отделяй первый вход от повторного, загрузку и выход от игры, неподвижную камеру от поворотов.
Для проверки движения по миру нужен отдельный воспроизводимый маршрут с загрузкой чанков.

## Неподвижная ферма v3 в Ryujinx

Проверь четыре профиля `farm-idle-v1` для `dense` на одной сборке M. Для каждого профиля
`ryujinx-smoke` запускает отдельные процессы `cold` и `repeat` в одной изолированной копии.
A загружает AppleSkin и Zoom. B добавляет инструментированный Atlas в Auto с выключенным радаром.
Для отдельной проверки C на ПК используй тот же пакет, что в B, с включённым радаром.

| Профиль | Что проверяет |
|---|---|
| A-performance | Полное окно и отсутствие событий Atlas |
| B-performance | Хуки Atlas без подробных строк |
| B-frames | Фазы, серверная дорожка, вызовы и источники CPU/GPU |
| B-diagnostics | Те же подробности и отсутствие снимков в коротком окне |

### Подготовка и запуск A и B

В Ubuntu из корня проекта собери M из проверенного коммита. Нужен приватный шаблон
`%LOCALAPPDATA%\HorizonNX\Ryujinx` с прошивкой, ключами и настройками.

```bash
set -eu
./horizon storage
REV=$(git rev-parse HEAD)
./horizon prepare --rev "$REV" --variant M
./horizon build --rev "$REV" --variant M
```

Задай `NRO` из выведенного каталога. Сверь версию 0.3.6M, ревизию, SHA-256 и поля
`frame_route_version=3`, `capture_log=true`, `frame_modes=["performance","frames","diagnostics"]`
и `frame_evidence=1` в `build.json`. В `MEMBER` укажи пакет Atlas, сверенный по SHA-256
с записью проверенной сборки форка. Для `WORLD` и `RUNTIME` используй проверенные входы только для
чтения. В `RESOURCES` укажи подготовленный каталог ресурсов. Пример использует стандартные пути рабочего
стенда. Переопредели переменные, если проверенные входы лежат в другом месте. Сохрани версии и
контрольные суммы всех входов, включая общие пакеты, конфигурацию эмулятора и графики. [Подготовка входов v2](#подготовка-a-dense-v2).

Выполни команды в той же оболочке Bash. Запиши `trial` в журнал. Для каждого профиля остаются
собственные `run/bench.json`, `manifest.json` и копия входов. При возобновлении сохрани
принятые пары и оставь в списке только недостающие. Используй прежние входы и ту же сборку.
Для пары, у которой уже создан каталог, выбери новый каталог опыта. После изменения игры нужна
новая сборка и единая ревизия для всей матрицы.

```bash
set -euo pipefail
umask 077
: "${NRO:?}" "${MEMBER:?}"
WORLD="${WORLD:-$PWD/.local/atlas-sp/switch/Horizon/saves/AtlasSpruce263}"
RUNTIME="${RUNTIME:-$PWD/.local/atlas-sp/auto/v2/Horizon-036M-Atlas-Bench/bench/horizon-wasm-std.wasm}"
RESOURCES="${RESOURCES:-$HOME/horizon-build/resources}"
HORIZON_BENCH_ROOT=$(realpath -e "$PWD/../horizon-mods/bench")
export HORIZON_BENCH_ROOT
trial=$(mktemp -d "$HORIZON_BENCH_ROOT/frame-3-XXXXXXXX")
trial=$(basename "$trial")
printf 'trial=%s\n' "$trial"
for pair in A-performance B-performance B-frames B-diagnostics; do
    variant=${pair%%-*}
    mode=${pair#*-}
    run="$trial/$pair/run"
    root="$HORIZON_BENCH_ROOT/$trial/$pair"
    inputs=("$NRO")
    if [ "$variant" = B ]; then inputs+=("$MEMBER"); fi
    python3 -B - "$trial" "$run" "$variant" "$mode" "$WORLD" "$RUNTIME" "${inputs[@]}" <<'STAGE'
import os
from pathlib import Path
import subprocess
import sys
import tempfile

trial, run, variant, mode, world, runtime, *inputs = sys.argv[1:]
base = Path(os.environ["HORIZON_BENCH_ROOT"])
parent = base / trial
if parent.resolve(strict=True) != parent or parent.parent != base or not parent.name.startswith(("frame-3-", "frame-4-")):
    raise ValueError("Invalid trial directory")
with tempfile.TemporaryDirectory(dir=parent, prefix="stage-") as tmp:
    template = Path(tmp).relative_to(base) / "Horizon-036M-Atlas-Bench"
    subprocess.run(["./horizon", "bench", "stage", template, *inputs, world, "--runtime", runtime,
                    "--variant", variant, "--farm", "dense", "--scenario", "farm-idle-v1",
                    "--mode", mode, "--smoke"], check=True)
    subprocess.run(["./horizon", "bench", "new", template, run], check=True)
STAGE
    ./horizon bench verify "$run/manifest.json" "$run/Horizon-036M-Atlas-Bench"
    ./horizon bench ryujinx-smoke "$run" --nro "$NRO" --resources "$RESOURCES" \
      > "$root/smoke.json" 2> "$root/launch.log"
done
```

Путь к эмулятору можно задать через `--exe`. Запускатель создаёт новую копию
`%LOCALAPPDATA%\HorizonNX\frame-*` с собственной виртуальной SD для каждой пары. Он сверяет
неизменность входов и первый результат, проверяет офлайн-настройки до и после каждого процесса
и читает журналы игры и эмулятора на признаки внешних обращений. В копии отключены Discord и
обновления. Игра блокирует обращения к внешним службам и проверку обновлений на маршруте v3.

- В `sdcard/` находятся переименованный в NACP `horizon.nro`, `args.txt`, `env.txt`, `client.txt` и `resources/`.
- В `sdcard/switch/Horizon-036M-Atlas-Bench-Smoke/` игра получает `world.hzb` и `profile.hzb`,
  восстанавливает `play/` и создаёт `results/<ID>/` для каждой попытки.
- В `cold/` и `repeat/` рядом с `sdcard/` сохраняются `run.json`, `ryujinx.log`, `log.txt` и `startup-trace.jsonl`.
  Профиль и журналы храни локально.

### Проверка результатов

Повторно прочитай оба результата из каждого `smoke.json`. При возобновлении используй сохранённый
каталог каждой пары и её собственный шаблон.

```bash
set -eu
for pair in A-performance B-performance B-frames B-diagnostics; do
    root="$HORIZON_BENCH_ROOT/$trial/$pair"
    for index in 0 1; do
        result=$(python3 -B -c 'import json, sys
with open(sys.argv[1]) as f:
    print(json.load(f)["results"][int(sys.argv[2])]["path"])' "$root/smoke.json" "$index")
        ./horizon bench frames-check "$result" --template "$root/run/bench.json" \
          > "$root/confirm-$index.json"
    done
done
```

Сверь `confirm-0.json` и `confirm-1.json` с результатами в `smoke.json` без поля `path`, а коды
выхода и `offline_config` — с обоими `run.json`. Для всей матрицы нужны восемь разных ID, коды
выхода 0, успешные офлайн-проверки, один и тот же SHA-256 исходного NRO во всех профилях, одинаковый SHA-256 NRO после правки NACP
и один хеш мира. У трёх B должен совпасть хеш Atlas. Первый результат
каждой пары должен остаться неизменным по `results_sha256`.

| Поле `frames-check` | Что означает `true` |
|---|---|
| `complete` | В `frames-v1.csv` есть начало, интервалы и конец, проверка целостности трассы прошла |
| `evidence_verified` | Запись хоста в `logs/frame-host-v1.jsonl` подтверждает состав, условия и границы окна по паспорту и трассе |
| `valid` | Результат прошёл все проверки своего шаблона, включая маршрут, журнал и требуемое для этой сборки подтверждение |
| `eligible` | Запуск прошёл проверку, есть подтверждение хоста, `smoke=false` и `input=neutral`. Для подробных режимов также нужны `calibration.kind=fixed` и `cpu_complete=true` на длинных кадрах. Сопоставимость всей серии проверяй отдельно |

У каждого запуска нужны `complete=true`, `valid=true`, `evidence_verified=true`, `smoke=true`,
`eligible=false` и `input=neutral`. `input=unavailable` оставляет запуск только для диагностики.
Активный ввод или смена камеры исключают приёмку.

- Проверь 106 действий подготовки, один маркер захвата, пять успешных `ready`, прогрев от 5 с,
  запись от 6 с до первой подходящей границы с целым последним интервалом и отсутствие потерь.
- Изменение входов или первого результата, лишний либо отсутствующий результат, чужой ID,
  неполное окно и параллельный профиль в результате или общем `perf/` исключают приёмку.
- В A нужны два компонента без активации и событий Atlas. В B нужны три компонента и однократное
  включение проб до прогрева. Сверь `calls = replies > 0` отдельно для `tick`, `frame` и `hud`
  внутри окна. Проверь Auto, нулевую маску радара, ноль запросов радара и видимых меток.
- В `performance` CPU и GPU для трассы выключены. Подробных строк фаз и GPU нет. В `frames`
  и `diagnostics` нужны подтверждённая серверная дорожка, учёт вызовов, включая короткие пары,
  которые округлились до нуля, и пустой `balance_errors`.
- Для подробных режимов сумма собственного времени фаз главного потока и явных пробелов равна
  `wall_us` в каждом кадре. Сервер, GPU и разбиение на время исполнения CPU и время вне исполнения
  читаются отдельно. Смотри `coverage` по всем кадрам и по длинным с `wall_us ≥ p95_us`.
  Если в любой выборке меньше 95%, запиши `longest_gap` и его соседние фазы для следующей проверки.
  Оставь неразмеченный интервал видимым.

**Архив v3.** Для старых сборок без обоих полей `frame_modes` и `frame_evidence` используй
ту же команду `frames-check` с исходным шаблоном архива. Возможны `complete=true` и `valid=true`
при `evidence_verified=false` и `eligible=false`. Такие результаты не включай в новую серию.
Если новый шаблон требует подтверждения, его отсутствие делает запуск недействительным.

### CPU, GPU и снимки

- `off_cpu_us` вычисляется как `wall_us − thread_cpu_us`. Эта дельта сама по себе не различает
  сон, блокировку и вытеснение. `disabled` означает выключенное измерение, `unavailable` означает
  недоступный счётчик, `read_error` означает отказ чтения границы. Измеренный ноль сохраняется.
  Превышение в пределах `epsilon_us` даёт `clamped_jitter` и ограничивает CPU длительностью кадра.
  При большем превышении `out_of_range` сохраняет исходную дельту, а расчётные поля остаются пустыми.
- Для пилота не задавай `--cpu-epsilon-us`. Проверь `calibration.kind=pilot`, источник и частоту,
  пробы занятого потока и известного сна, `pilot_ok` и пропуски CPU по обеим выборкам. Пилот
  проверяет счётчик в своей среде. До зачётной серии на Lite отдельно откалибруй тот же источник
  на устройстве вне окна и зафиксируй единый `--cpu-epsilon-us` при подготовке подробных профилей.
  Сверь `calibration.kind=fixed` и допуск в отчётах. Для вывода о работе и ожиданиях на длинных
  кадрах Lite нужны `ok` или `clamped_jitter` во всей длинной выборке. При пропуске укажи кадр
  и оставь вывод частичным.
- `gpu_statuses` показывает, пришла ли штатная пара отметок GPU для исходного кадра.
  `gpu_coverage` описывает охват работы этими отметками. При `ok` охват может оставаться
  `partial` или `unknown`. Допустимые `unsupported` и `pending_at_close` требуют явной записи,
  а отсутствующее измерение нельзя подставлять как ноль.
- У обоих подробных режимов в smoke должно быть `snapshots_ok=0`. Снимки есть только в полном
  `diagnostics` на контрольных сроках 10 и 20 с от начала окна, при первом подходящем `control`.
  Пропущенный срок, ошибка или пустой снимок исключают оценку стоимости снимков. Проверь оба
  фактических времени и статусы в полном окне отдельно.

### Итог проверки в Ryujinx

Сборка 0.3.6M из `fbfcc25db4` прошла все четыре пары. В порядке `cold / repeat` получено 356/355 интервалов
для A-performance, 267/314 для B-performance, 278/308 для B-frames и 260/310 для B-diagnostics.
Все восемь захватов прошли повторное чтение с нейтральным вводом. Во всех B за окно подтверждено
120 пар вызовов и ответов `tick`, а число пар `frame` и `hud` совпало с числом интервалов.
У A событий Atlas нет.

Все 1 156 подробных интервалов сошлись точно и получили ответ GPU `ok` с охватом `partial`.
Разметка покрыла 98,55–98,85% времени во всех кадрах и 99,29–99,41% в длинных. CPU был валиден
в 1 155 интервалах. В повторе B-diagnostics кадр 144 получил `out_of_range` при исходной дельте CPU
27 464 мкс и `wall_us=27185`. Этот кадр вне длинной выборки. Во всех подробных запусках
пилот счётчика `thread_ticks` прошёл, снимков было ноль. Результат подтверждает путь захвата и
проверки. Для оценки FPS, p95, цены записи или вклада Atlas нужны серии на Lite.

### Завершение и сбои

При сбое останови серию. Сохрани первую причину и стадию из `failure`, если хост успел их записать,
а также `launch.log`, `run.json` и хеши входов. Проверяй результат даже при отсутствии CSV.

Если игра сообщила о выходе через AM и Ryujinx записал `ServiceAm Exit: Stubbed.`,
запускатель один раз просит закрыть окно процесса с тем же EXE, профилем и NRO.
В `cold/close.json` или `repeat/close.json` сохраняются обе строки и результат запроса.
В копии отключено подтверждение выхода. Для приёмки по-прежнему нужен нулевой код выхода
эмулятора и успешная проверка данных. При ошибке или таймауте (660 с) автоматического повтора нет.

## Отчёт о кадре и серии на Lite

Используй одну проверенную M и отдельное дерево на ПК. Вся серия хранится локально. Входы,
шаблоны и копии результатов сохраняй до конца проверки. Команды рассчитаны на Bash в Ubuntu
из корня проекта с переменными из [подготовки](#подготовка-и-запуск-a-и-b).
Для нового опыта **замени** создание `trial` в примере выше следующим блоком. Затем
выполни цикл Ryujinx и [общую проверку](DEVELOPMENT.md#проверки) этой ревизии.
В обоих циклах укажи `$trial/smoke/$pair` вместо `$trial/$pair` для `run` и `root`.
Временную подготовку оставь в корне опыта. При продолжении восстанови имя каталога и
сверь сохранённые результаты. Запускай только недостающие пары.

```bash
work=$(mktemp -d "$HORIZON_BENCH_ROOT/frame-4-XXXXXXXX")
trial=$(basename "$work")
printf '%s\n' "$work"
mkdir "$work"/{build,smoke,lite,data,reports,observations,series}
cp "$NRO" "$NRO.release.json" "$(dirname "$NRO")"/{build.json,SHA256SUMS} "$work/build/"
NRO="$work/build/horizon-0.3.6M.nro"
```

### Один результат

Нужны исходный `run/bench.json` на ПК и одна неизменённая копия `results/<ID>` под тем же
именем. Для примера возьми первый пилот из следующего раздела. Задай `id` по новому каталогу.
Все пути к результатам и отчётам ниже абсолютные. Каталог назначения должен быть новым,
вне входов, с уже существующим родителем, без ссылок и `..`.

```bash
result="$work/data/${id:?}"
template="$work/lite/pilotF/run/bench.json"
./horizon bench frames-check "$result" --template "$template"
./horizon bench frames-report "$result" --template "$template" --out "$work/reports/$id"
```

При отказе `frames-check` запусти вторую команду отдельно для диагноза. Успех даёт код 0,
невалидный прогон — 1. У `frames-report` код 2 означает ошибку аргументов, входного пути,
шаблона или публикации. Для отдельной справки можно добавить `--clocks 1020 461 1331 --clock-source meter`.
Эти числа останутся неподтверждёнными. Для квалификации создавай отчёт без этих аргументов.

Открой `index.html` локально. Сначала сверь ID, режим и качество данных. Выбери пик на шкале,
соседние интервалы и связанные события. Для длинного интервала сравни собственное время
операций, остаток обёрток и пробелы. В `Idle` различаются обработка системных сообщений,
сброс логов, вход в мир и серверные пакеты. Пропущенный источник CPU или GPU оставляет
значение неизвестным. Длительность `ServerWait` уже входит в снимок. В `summary.json`
сохранены метрики и статусы, в `frames.csv` — интервалы. При неполной трассе проверь
первую ошибку и доступные строки. При обрыве до CSV диагноз возможен без FPS и кадров.

### Профили и перенос

Подготовь три незачётных B в порядке `pilotF` (frames), `pilotD` (diagnostics), `P`
(performance). Для каждого задай имя и режим. Полный запуск проходит без `--smoke`.
Служебный P остаётся пилотом даже при `eligible=true`. В зачёт идут только новые ID.

```bash
prepare_lite() {
    local name=$1 variant=$2 mode=$3 base="$trial/lite/$1" folder=Horizon-036M-Atlas-Bench
    local run="$base/run" template="$base/stage/$folder" transfer="$base/transfer/$folder"
    local -a inputs=("$NRO") detail=()
    if [ "$variant" = B ]; then inputs+=("$MEMBER"); fi
    if [ "$#" = 4 ]; then detail=(--cpu-epsilon-us "$4"); fi
    ./horizon bench stage "$template" "${inputs[@]}" "$WORLD" --runtime "$RUNTIME" \
      --variant "$variant" --farm dense --scenario farm-idle-v1 --mode "$mode" "${detail[@]}"
    ./horizon bench new "$template" "$run"
    ./horizon bench verify "$run/manifest.json" "$run/$folder"
    ./horizon bench reusable "$run" "$transfer"
    sha256sum "$HORIZON_BENCH_ROOT/$transfer"/{args.txt,client.txt,env.txt,horizon.nro,profile.hzb}
}
prepare_lite pilotF B frames
prepare_lite pilotD B diagnostics
prepare_lite P B performance
```

Перед переносом сверь каждый профиль на ПК. Пример для `pilotF` использует собранный
локальный `bench-reset` из `./horizon check`. На свежей временной копии дважды восстанови чистую игру.
Сверь два разных ID, содержимое `bench.json` с эталоном с учётом замены ID и неизменность
мира, профиля, настроек и NRO.

```bash
name=pilotF
folder=Horizon-036M-Atlas-Bench
scratch=$(mktemp -d "$work/check-XXXXXXXX")
boot="$scratch/$folder"
cp -r "$work/lite/$name/transfer/$folder" "$boot"
./horizon bench seed "$trial/lite/$name/run" "${boot#"$HORIZON_BENCH_ROOT"/}/world.hzb"
sha256sum "$boot"/{args.txt,client.txt,env.txt,horizon.nro,profile.hzb,world.hzb} > "$scratch/inputs.sha256"
helper="$HOME/build-cache/horizon/bench-reset/debug/bench-reset"
first=$("$helper" --launch "$boot")
second=$("$helper" --launch "$boot")
test "$first" != "$second"
sha256sum --check "$scratch/inputs.sha256"
```

На SD работай только по сигналу владельца по [правилам переноса](#консоль-и-данные).
Проверь каталог `/switch/Horizon-036M-Atlas-Bench/`, хеши и сохранность новых результатов.
В этом каталоге заранее разрешена замена только проверенного `profile.hzb`. Для замены
`horizon.nro` и любой другой записи или удаления получи отдельное согласие на путь и действие.
Сохрани проверенный общий мир. При нескольких заменах записывай NRO последним. Перечитай
изменённые файлы и сверь SHA-256. После сбоя заново открой DBI и проверь состояние.
Для каждой попытки запиши назначение и исходный список ID. Пользователь открывает иконку
один раз и оставляет управление в покое. После его сигнала забери только новый результат
и недостающие общие журналы. Проверь копию до следующего старта.

### Условия и допуск пилотов

Перед первой попыткой зафиксируй в `$work/conditions.json` мир, графику и способ наблюдения
частот на всём окне. Далее приведены **синтетические** данные для примера формата. Подставляй
свои проверенные значения, ID и SHA-256. Указывай наблюдаемые CPU, GPU и RAM по порядку,
десятичными строками в МГц. Для точного показания нужен `exact` с шагом `null`, для округления
до ближайшего деления — `nearest` с известным шагом. Допуск равен половине шага, максимум
1 МГц. Настройка профиля сама по себе частоты не подтверждает.

```json
{
  "world_sha256":"1e7c6abdd3704f8bcdb60ca8c7ea52a437832880e2b3a8f13c0f467da63f490c",
  "graphics":{"render_distance":8,"simulation_distance":6,"lod_distance":0,"lod_used":0,
              "far_detail":"Full","resolution_scale":100,"vsync":"on","max_fps":60},
  "clocks":{"device":"synthetic","console_mode":"handheld","cache":"warm","source":"synthetic",
            "profile":"high","method":"fixture","unit":"MHz","mhz":["1020","460.8","1331"],
            "step_mhz":[null,"1",null],"rounding":["exact","nearest","exact"]}
}
```

Дай каждой попытке собственный каталог `$work/observations/<attempt>`. Сохрани до запуска
`before.json` со всеми имеющимися ID и SHA-256 проверенного на SD файла `profile.hzb`.
Здесь перед запуском ещё нет результатов.

```json
{"ids":[],"profile_sha256":"a48729cf4d92420fe466933a7d96659d5b6f802ce433ffe188724859cb03ece9"}
```

Для каждого пилота и зачётного запуска сохраняй `before.json` рядом с `observation.json`.
Проверь, что старые ID сохранились и появился ровно один новый. Между пилотами результаты
должны оставаться на месте. После запуска добавь исходную запись показаний. Укажи её
относительный путь, SHA-256, полный список ID после запуска и точные границы окна из
трассы в микросекундах. Сопоставь наблюдение со всем окном. Первый пилот F может быть
холодным, тогда запиши `"cache":"cold"`. При неизвестных показаниях, колебаниях или
троттлинге останови приёмку и сохрани причину.

```json
{
  "device":"synthetic","console_mode":"handheld","cache":"warm","source":"synthetic",
  "profile":"high","method":"fixture","stable":true,"throttled":false,"mhz":["1020","461","1331"],
  "start_us":16000000,"end_us":46000000,"capture":"dense_B_734f85ea0c4d47a48b4bac234864d954",
  "profile_sha256":"a48729cf4d92420fe466933a7d96659d5b6f802ce433ffe188724859cb03ece9",
  "after":["dense_B_734f85ea0c4d47a48b4bac234864d954"],"evidence":"sample.txt",
  "evidence_sha256":"714c44fa3e6aab6e9c2c9aaf59af8f56effe724d40c74059bf490f67a770400f"
}
```

#### Наблюдение с HOC на Lite через USB

Для **нового** опыта с HOC 2.1.0 можно заранее выбрать `hoc-csv-v1`. В этом режиме `mhz`
задаёт точные системные частоты под нагрузкой. Значения из `config.ini` не подходят
в качестве наблюдения. В каждом отсчёте проверяем отдельно
[системную частоту и показание датчика](https://github.com/Horizon-OC/Horizon-OC/blob/2.1.0/Source/hoc-clk/sysmodule/src/board/board_freq.cpp#L111-L151).
Пример объекта `clocks` для `conditions.json` приведён с условным Title ID. Сверь ID
и часовой пояс на своей консоли до первого пилота.

```json
{"device":"Switch Lite","console_mode":"handheld_charging_usb","cache":"warm",
 "source":"Horizon OC 2.1.0 context.csv","profile":"USB fixed","method":"hoc-csv-v1",
 "title_id":"0100123456789ABC","utc_offset_minutes":300,"unit":"MHz",
 "mhz":["1224","460.8","1600"],"step_mhz":[null,null,null],"rounding":["exact","exact","exact"]}
```

1. До запуска сохрани копию текущего `context.csv` до последнего полного перевода строки.
   В `before.json` рядом с `ids` и `profile_sha256` добавь объект `hoc`. В нём `bytes` и
   `sha256` относятся к этим байтам, `clocks` — копия эталона. Для холодного первого F
   укажи в этой копии `"cache":"cold"`. Для серии сделай это до `reserve`.
2. В каталог попытки скопируй полный журнал после запуска под именем `hoc-context.csv`
   и создай `after.json` с полем `ids` по новому списку каталогов. Задай `result`, `template`
   и `attempt` по этой попытке. Следующая команда выводит разбор без записи файлов.

```bash
./horizon bench frames-series hoc "$result" --template "$template" \
    --conditions "$work/conditions.json" --attempt "$attempt"
```

3. Отдельно проверь признаки троттлинга за всё окно и сохрани основание проверки.
   В `after.json` укажи `throttled` по наблюдению. Если сведений нет, оставь `null`.
   В CSV нет прямого флага троттлинга. Предпросмотр с `verified=false` не даёт допуска.
   При подтверждённом отсутствии троттлинга (`false`) повтори команду с `--write`.
   Она создаст новый `observation.json`. Квалификация, привязка и сравнение повторно
   сверяют исходный CSV и решение в `after.json`.

Проверяем только дописанные строки. Время маркера с ID в `latest.log` задано с точностью
до секунды. К нему прибавляем границы из трассы, включаем всю неопределённую секунду
и ещё по секунде с каждой стороны. Нужны отсчёты, охватывающие обе границы, один
Title ID, один профиль и интервалы до 500 мс. Пересечение проверенных окон запрещено.

Пределы ниже — критерии отбраковки для этой методики. Они не описывают паспортную
точность HOC и не меняют правила `exact` и `nearest` для ручного наблюдения.

- Все три `*_hz` должны точно совпасть с опорой в каждой строке. По `*_real_hz`
  требуем точного GPU, отклонения RAM до 1 МГц и CPU до 1% в каждом отсчёте.
  Модуль отклонения среднего CPU по всем строкам ограничен 1 МГц, чтобы отсеять
  устойчивый сдвиг. [Показания CPU и GPU могут повторяться](https://github.com/Horizon-OC/Horizon-OC/blob/2.1.0/Source/hoc-clk/sysmodule/lib/nxExt/src/t210.c#L124-L211).
  Число строк не равно числу независимых измерений.
- Дополнительно отклоняем окно при температуре SoC вне диапазона 0 < T < 70 °C
  или `avg_mw` ниже −6400. Это консервативная проверка [ограничений HOC](https://github.com/Horizon-OC/Horizon-OC/blob/2.1.0/Source/hoc-clk/sysmodule/src/clock_manager.cpp#L196-L216).
  Нулевые показания мощности при USB не подтверждают запас по питанию.
- При отказе сохрани результат для разбора. Не выбирай более удобный участок CSV,
  не меняй пороги внутри опыта и не переноси прежние пилоты в новую квалификацию.

#### Квалификация

Для каждого пилота создай [отдельный отчёт](#один-результат) со своим шаблоном.
В `$work/pilots.json` укажи пути от `$work`. Здесь имена каталогов попыток совпадают с
именами пилотов. В `transfer` указывай родителя `Horizon-036M-Atlas-Bench`.

```json
{"version":1,"nro":"build/horizon-0.3.6M.nro","conditions":"conditions.json","pilots":[
  {"template":"lite/pilotF/run/bench.json","transfer":"lite/pilotF/transfer",
   "result":"data/dense_B_734f85ea0c4d47a48b4bac234864d954","observation":"observations/pilotF/observation.json",
   "report":"reports/dense_B_734f85ea0c4d47a48b4bac234864d954/summary.json"},
  {"template":"lite/pilotD/run/bench.json","transfer":"lite/pilotD/transfer",
   "result":"data/dense_B_aa38964d1a23453ab5dec4688f432aa1","observation":"observations/pilotD/observation.json",
   "report":"reports/dense_B_aa38964d1a23453ab5dec4688f432aa1/summary.json"},
  {"template":"lite/P/run/bench.json","transfer":"lite/P/transfer",
   "result":"data/dense_B_48f5e4bad7374381920914544d79a891","observation":"observations/P/observation.json",
   "report":"reports/dense_B_48f5e4bad7374381920914544d79a891/summary.json"}
]}
```

```bash
./horizon bench frames-series qualify "$work/pilots.json" --out "$work/qualified"
```

Код 1 означает ошибку входа или отказ в допуске. Если каталог создан, изучи `pilots[].issues`.
Проверь три независимых результата в `qualified/qualification.json`. Для продолжения
нужен `capture_ready`. Проверь нулевые потери, запас ≥20% на каждой активной дорожке,
стеке и очереди перехода. Служебные записи должны быть заполнены полностью, 5/5 для P и F,
7/7 для D. У F проверь покрытие ≥95% в целом и на длинных кадрах. У D проверь два снимка
в первых подходящих `Control` после 10 и 20 секунд, длительность и связь с интервалами.
При пробеле разбери соседние кадры до серии.

- `memory_verified` требует подтверждённого максимума арены во всех трёх режимах. Счётчик
  newlib охватывает время от старта процесса до выгрузки таблиц источников, включая кэши.
  Бюджет записи и выгрузки проверяется отдельно. Эти величины не складывай.
- `cpu_calibrated` требует согласованных подробных пилотов. Для пригодных проб
  `epsilon_us` равен большему из 10 и максимального превышения в занятых пробах в мкс.
  Превышение свыше 25 мкс исключает калибровку. Возьми допуск из `qualified/calibration.json`
  до серии и оставь неизменным. При отсутствии калибровки остаётся независимое сравнение
  A и P в `performance`, если остальные условия подтверждены.

```bash
prepare_lite A A performance
epsilon=$(python3 -B -c 'import json,sys
d=json.load(open(sys.argv[1]))
print(d["epsilon_us"] if d["verified"] else "")' "$work/qualified/calibration.json")
kinds=(atlas)
if [ -n "$epsilon" ]; then
    prepare_lite F B frames "$epsilon"
    prepare_lite D B diagnostics "$epsilon"
    kinds=(frames memory atlas)
fi
```

Проверь новые профили тем же способом. Для P используй эталон пилота. Все три пилотных
ID исключаются из зачёта.

### Три серии по три пары

При `cpu_calibrated=false` пропусти F и D. Готовь, замораживай и сравнивай только
`atlas`. При продолжении в новой оболочке восстанови `kinds=(atlas)` или, для полной
серии с подтверждённой калибровкой, `kinds=(frames memory atlas)`.

Сохрани в `$work` конфигурации для выбранных серий. Меняй `kind`, уникальный `series_id`, стороны с их
путями и для `atlas` задай `"calibration":null`. Пример `frames.json` использует общие
условия и результаты квалификации.

```json
{
  "version":1,"kind":"frames","series_id":"lite-frames-1","nro":"build/horizon-0.3.6M.nro",
  "left":{"name":"P","template":"lite/P/run/bench.json","transfer":"lite/P/transfer"},
  "right":{"name":"F","template":"lite/F/run/bench.json","transfer":"lite/F/transfer"},
  "order":[["L","R"],["R","L"],["L","R"]],
  "conditions":"conditions.json","calibration":"qualified/calibration.json",
  "qualification":"qualified/qualification.json"
}
```

| Файл и `kind` | L | R | Порядок | Разность p95 |
|---|---|---|---|---|
| `frames.json`, `frames` | P | F | PF FP PF | цена записи F − P |
| `memory.json`, `memory` | F | D | FD DF FD | цена снимков D − F |
| `atlas.json`, `atlas` | A | P | AP PA AP | добавка Atlas P − A |

Заморозь планы до первого зачётного запуска. Запиши SHA-256 каждого плана отдельно. Оставь исходные
файлы на месте. Каждый старт получает новый ID, даже при двух одинаковых профилях подряд.

```bash
for kind in "${kinds[@]}"; do
    ./horizon bench frames-series freeze "$work/$kind.json" --out "$work/series/$kind"
    sha256sum "$work/series/$kind/plan.json"
done
```

Для одной позиции посмотри `next`, сверь номер попытки, имя и хеш профиля с SD.
В отдельном каталоге сохрани `before.json` как выше и зарезервируй позицию до запуска.

```bash
series="$work/series/${kinds[0]}"
./horizon bench frames-series status "$series"
attempt="$work/observations/${kinds[0]}-1-1"
./horizon bench frames-series reserve "$series" --before "$attempt/before.json"
```

После сигнала владельца проверь ровно один новый ID, скопируй результат, запиши наблюдение
и обнови `id`. Проверь одиночный отчёт с шаблоном назначенного профиля. Затем выполни

```bash
./horizon bench frames-series bind "$series" "$work/data/${id:?}" --observation "$attempt/observation.json"
./horizon bench frames-series status "$series"
```

При восстановлении сначала вызови `status` и проверь SHA-256 плана. При открытой позиции
закончи проверку этой попытки. Если результата нет, сохрани список после запуска в
`after.json` вида `{"ids":[]}` с фактическими ID и закрой попытку явно.

```bash
./horizon bench frames-series reject "$series" --reason no_result --after "$attempt/after.json"
./horizon bench frames-series status "$series"
```

Для нескольких новых ID используй `ambiguous_ids`, при прерывании — `interrupted`.
У отказа `bind` код 1. Проверь журнал через `status` перед повтором. Если попытка уже
закрыта с отказом, оставь её и причину в журнале. После отказа второго старта первый
становится `superseded`. В обоих случаях повтори пару с начала по `next`, с новым номером
попытки, новыми каталогами и запусками. При повреждении входа останови серию.
Не редактируй журнал, не заменяй ранее принятый результат и не переноси запуск в другую пару.

### Сводка и решение

После каждого блока можно передать только готовые серии и указать новый выходной каталог.
Для отдельного A/B используй `./horizon bench frames-compare "$work/series/atlas" --out "$work/atlas-only"`.
Для полного итога все серии должны опираться на одну тройку пилотов. Собери их вместе.

```bash
./horizon bench frames-compare "$work/series/frames" "$work/series/memory" \
    "$work/series/atlas" --out "$work/final"
```

Открой `final/index.html`. Из пары перейди к обоим отчётам в `runs/<ID>/`. Переноси каталог
целиком. Сверь `pairs.csv` и `comparison.json`. Код 0 подтверждает переданные серии,
для всего комплекта дополнительно нужен `delivery_complete=true`. Код 1 означает
отказ, неполную серию или ошибку чтения и публикации, код 2 — неверные аргументы.
При неполной сводке смотри `missing`, ошибки и ссылки на доступные попытки.
При повторном чтении после восстановления выбери новый каталог.

Для каждой пары вычисляй p95 справа минус p95 слева и падение FPS
`100 × (1 − FPS справа / FPS слева)`, независимо от порядка запуска. Оставь три
разности, медиану и размах. Кадры разных запусков не объединяй. Бюджет записи принят,
если медиана добавки p95 ≤1 мс и медиана падения FPS ≤3%. Снимки оцени отдельно.
Для Atlas воспроизводимый сдвиг требует одного знака и модуля ≥3 мс во всех трёх парах.
Размах больше модуля медианы означает нестабильную величину эффекта. Указывай условия
и ограничения измерения. Причину отдельного пика проверяй новым опытом.

## Atlas · маршрут фермы v2

[Подготовка и отчёт](../../tools/atlas_bench.py) · [Сцены и сравнение](../../tools/atlas_farm.py).
Маршрут фермы v2 содержит 14 сцен, повороты в городе и на ферме, 15 с прогрева и окно фермы 62 с
с минимумом 60 активных секунд. Старый `atlas-sp-v2` из 35 сцен проверяет хранилище и переходы слоёв.
Эти маршруты нельзя объединять.

| Вариант | Настройка | Вопрос |
|---|---|---|
| BASE | deko3d без switch-mods | Как работает игра без загрузки Switch Wasm при той же общей платформе? |
| M0 | M с пустой папкой модов | Какова добавка поддержки Switch Wasm по сравнению с BASE? |
| A | AppleSkin и Zoom без Atlas | Как работает сама игра с остальным комплектом? |
| B | Atlas Auto, все категории радара выключены | Сколько добавляют карта и фоновая работа относительно A? |
| C | Тот же Atlas Auto с радаром | Сколько добавляет радар относительно B и весь Atlas относительно A? |

### Подготовка A dense v2

Только на ПК. Нужны локальные тестовые данные, действительный оригинал NRO с `SHA256SUMS` и
`.nro.release.json` рядом. Выбери `NRO` из конкретной серии. Для этой проверки не используй `--smoke`.
Пример рассчитан на сохранённые входы серии 0.3.6M в Ubuntu.

```bash
B="$PWD/.local/atlas-sp"
world="$B/switch/Horizon/saves/AtlasSpruce263"
runtime="$B/auto/v2/Horizon-036M-Atlas-Bench/bench/horizon-wasm-std.wasm"
export HORIZON_BENCH_ROOT="$(realpath -m "$PWD/../horizon-mods/bench")"
template="templates/A-dense-v2/Horizon-036M-Atlas-Bench"
./horizon bench stage "$template" "${NRO:?задай путь к исходному NRO}" "$world" \
  --runtime "$runtime" --variant A --farm dense
./horizon bench new "$template" runs/A-1
folder="$HORIZON_BENCH_ROOT/runs/A-1/Horizon-036M-Atlas-Bench"
./horizon bench verify runs/A-1/manifest.json runs/A-1/Horizon-036M-Atlas-Bench
```

Для одноразовых профилей используй `new` с тем же шаблоном и свободным именем, например `runs/A-2`.
Для автономных повторов подготовь один профиль и перейди к разделу «Повторы одной иконкой на Lite».
Для фермы проверяется исходный мир, создаётся отдельный ID и меняется хеш маршрута.
Рядом с рабочей папкой сохраняются исходные `bench.json`, `route.json` и пофайловый манифест.
Одноразовую рабочую копию запускай один раз. Для новых NRO клиент перед первой командой фермы создаёт
`route.started` и прекращает запуск при наличии этой отметки, `route.done` или ошибке записи.
При прерывании одноразового маршрута подготовь новую копию. Старые NRO не защищены от повторного запуска.
Для сборок с `capture_log=true` в паспорте проверяется ID также в журнале игры.
В новые серии включай отдельный журнал на каждый запуск. Повтор журнала отклоняется.
Проверь `bench.json`, `route.json` и фактический
состав `bench/horizon-mods`. A должен содержать два пакета, `smoke=false`, `farm=dense`, `route_version=2`.
Сравни мир, два общих мода, среду, настройки и NRO с манифестом этой серии. `stage` меняет заголовок NRO,
поэтому хеш исходника `original` и хеш подготовленного `horizon.nro` различаются. ID захвата уникален.
Маршрут и список включённых модов зависят от варианта. Сверяй их через `report`.

В новых профилях нет Coordinates HUD. Старые отчёты с ним проверяются по прежнему хешу пакета.
Для сравнения с новым A заново сними B и C без Coordinates HUD. Не смешивай комплекты в одной серии.

Для B и C между NRO и миром укажи диагностический пакет, вариант задай явно.
Для BASE и M0 нужен `build.json` рядом с соответствующим NRO. Обе сборки делай из одного коммита.
Варианты отличаются функцией `switch-mods` при одинаковых deko3d, кэше аллокатора и входах сборки.
Для A и M0 используй один NRO. Общая инфраструктура модов остаётся и в BASE. Для каждого запуска нужен чистый мир.
В режиме автономных повторов игра готовит его сама. На старом NRO повторный запуск использованного профиля добавит ещё 100 коров. Сохрани вне профиля
`bench.json`, `route.json`, параметры, CSV, соответствующий лог игры, профиль `.hzperf` и отчёт.

### Сверка и восстановление на ПК

Все пути ниже относительны к внешнему `HORIZON_BENCH_ROOT`. Для уже подготовленного запуска
используй его исходный манифест. Для отдельной копии сохрани новый вне исходного каталога.

```bash
./horizon bench manifest source inventory.json
./horizon bench verify inventory.json partial
./horizon bench resume inventory.json source partial
```

`partial` — существующая папка ПК. Сверка показывает отсутствующие, лишние и изменённые пути,
включая скрытые файлы. Код 0 означает совпадение, 1 — расхождение, 2 — ошибку входа.
`resume` проверяет источник и докопирует только недостающее, NRO в конце. При изменённых
или лишних файлах операция останавливается. Эти команды не работают с DBI или MTP.

### Повторы одной иконкой на Lite

Для серии используй игровой NRO с поддержкой `profile.hzb`. При каждом запуске игра читает
неизменяемые шаблоны, создаёт новый ID и начинает маршрут в отдельном от эталона рабочем мире.
Между повторами одного варианта достаточно снова открыть **Horizon 0.3.6M - Atlas Bench**
в hbmenu. После прерывания тоже можно открыть его заново. Предыдущий ID останется незавершённым.

Подготовь проверенный профиль `runs/A-1` один раз по инструкции выше. На ПК выполни

```bash
./horizon bench reusable runs/A-1 transfer/A
./horizon bench seed runs/A-1 transfer/A-world/world.hzb
```

Первую команду выполняй для каждой новой сборки или варианта, вторую — один раз на мир.
После согласования установки перенеси из `transfer/A` в `/switch/Horizon-036M-Atlas-Bench/`
файлы `args.txt`, `env.txt`, `client.txt`, `profile.hzb` и последним `horizon.nro`.
Рядом нужен `world.hzb`. Если эталон уже есть в `/switch/bench-reset/world.hzb`, игра прочитает
его оттуда при отсутствии файла рядом с NRO. Передавать мир повторно и запускать утилиту не нужно.
При смене варианта сверь хеши этих пяти файлов и передай только изменившиеся.
Старые NRO без поддержки автономных повторов не умеют читать такой профиль.

- Игра проверяет хеши параметров и NRO, индекс мира и содержимое используемых файлов.
  Рабочий каталог `play/` принадлежит только бенчмарку. Он сохраняет кэш движка.
  Перед стартом игра отбрасывает одноразовые данные предыдущего мира, восстанавливает параметры
  и подготавливает регионы вокруг точек маршрута. Остальные регионы доступны по запросу.
  Обычные сохранения и прежняя папка `bench/` остаются в стороне.
- Результаты каждого старта находятся в `results/<ID>/`. Для анализа бери его `bench.json`,
  `route.json`, `logs/latest.log`, `atlas-*.csv`, `report.json` и отметки маршрута. Файлы
  `.hzperf` по-прежнему лежат в `perf/` с отметкой времени. Общие `startup-trace.jsonl`
  и журнал Switch сохраняй до следующего запуска, когда нужна диагностика загрузки.
- Первый запуск с холодным кэшем отмечай отдельно. Для сравнения используй одинаковую версию
  игры и подготовку кэша. Не смешивай одноразовые и автономные запуски в одной серии.

### Старые одноразовые сборки с Bench Reset

`bench-reset.nro` — отдельная утилита для маршрута фермы v2. Она работает с уже использованной
копией в `/switch/Horizon-036M-Atlas-Bench/`. Первый профиль установи обычным способом.
Для следующих запусков с тем же миром передай эталон один раз. Игровой NRO не меняется.
Пример для перехода с M0 на A и следующего повтора A использует готовые папки от `bench new`.

```bash
./horizon bench build-reset
./horizon bench seed runs/A-1 transfer/world.hzb
./horizon bench request runs/A-1 runs/M0-1 transfer/next.hzb
# После завершения A-1 и подготовки A-2
./horizon bench request runs/A-2 runs/A-1 transfer/A-2/next.hzb
```

Команды выполняются на ПК. `build-reset` печатает путь к NRO. Остальные пути относительны
к `HORIZON_BENCH_ROOT`. Для `request` укажи сначала новый запуск, затем предыдущий и свободный
выходной путь. Архив задания содержит параметры, маршрут с новым ID, среду и пакеты модов.
Если меняется исполняемый файл, например при переходе с BASE на M0, отдельно установи
`horizon.nro` из нового профиля. Утилита сверит его SHA-256 с новым паспортом.

1. Сохрани результаты предыдущего запуска на ПК по правилам ниже. Отдельно согласуй перенос
   и восстановление тестовой папки. Для первой установки помести в `/switch/bench-reset/`
   три файла с точными именами `bench-reset.nro`, `world.hzb`, `next.hzb`.
   Для очередного повтора замени только `next.hzb`. После переноса сверь размеры.
2. Закрой MTP и запусти **Horizon Bench Reset** в hbmenu. Утилита проверяет оба архива,
   ID предыдущего запуска, отметку `route.started` и хеш мира. Она сверяет файлы по содержимому,
   дописывает отсутствующие, заменяет изменённые и убирает результаты работы игры внутри
   тестового сохранения, его настройки, кэш и устаревшие пакеты. Другой мир в `bench/saves/`
   блокирует восстановление. Совпадающие регионы, включая пустые, остаются на месте.
3. Только после сообщения `Ready` с ожидаемым ID запусти тестовый **Horizon Atlas Bench**
   один раз. При ошибке проверь `/switch/bench-reset/log.txt`. Если восстановление прервалось,
   повтори его с теми же файлами. До завершения отметка блокирует запуск маршрута.
   После успешного восстановления повторное применение задания отклоняется.

CSV и профили в `perf/` остаются под уникальными именами. В `/switch/bench-reset/history/<ID>/`
сохраняются предыдущие паспорт, маршрут, параметры, отметки и доступные отчёт, трасса и журнал игры.
Общий журнал Switch сохрани отдельно на ПК до следующего запуска игры.

### Консоль и данные

- Устройство и обычные миры игрока не трогай без поручения. Согласие на чтение не разрешает запись.
  Для установки нужно отдельное согласование точного тестового пути и операции. Разрешение на одну установку не распространяется на следующую.
- Перед заменой или удалением файлов бенчмарка проверь, какие важные данные можно потерять.
  Сохрани на ПК только то, что нельзя восстановить, например результаты прогона (CSV, отчёт, нужные логи
  и `.hzperf`), ручные настройки и уникальные изменения мира. Проверь сохранённые файлы.
  Если нужная версия уже есть на ПК, повторно её не копируй.
- Не копируй весь тестовый профиль. NRO, пакеты модов, ресурсы, кэши и тестовый мир, которые можно
  восстановить из исходников или готового пакета, резервировать не нужно.
- При точечной правке, например в `bench/options.txt`, перечитай с SD только изменённые файлы и сверь
  их с ожидаемым результатом. Остальной профиль не копируй.
- При полной установке в `/switch/Horizon-036M-Atlas-Bench/` сверь вариант и ID запуска с новым `bench.json`.
  Для первой установки передавай в пустую папку все файлы, включая скрытые настройки, NRO последним. Для A не используй `dbi-camera-v2.ps1`,
  который привязан к прежнему пакету C. Сверь имена и размеры с манифестом на ПК. Для проверки SHA-256
  перечитай только `bench.json`, `route.json`, параметры запуска и файлы, при передаче которых возникли ошибки.
- Не переименовывай каталоги. После сбоя MTP проверь фактическое состояние в новом сеансе DBI до повторных
  действий. Штатный профиль и соседние резервные каталоги оставь в покое.
- [Общий генератор профиля](../../tools/switch_test_profile.py) для устройства задаёт `--game-dir ../Horizon`.
  Для изолированного Atlas Bench используй `stage` с `--game-dir bench`. Отдельная папка NRO сама по себе
  не изолирует мир. Логи и ресурсы остаются локальными.

### Анализ и решение

Для одной записи задай пути к соответствующим файлам, вариант и плотность. Пример для A в зачётной серии
требует номер повтора от 1 до 3 и фактические частоты в МГц. Сохраняй каждый JSON под новым именем.

```bash
python3 tools/atlas_bench.py report "$CSV" --log "$LOG" --bench "$folder/bench.json" \
  --variant A --farm dense --repeat "$REP" --clocks "$CPU" "$GPU" "$RAM"
```

Если частоты неизвестны, замени `--repeat` и `--clocks` на `--pilot`. Проверяй код выхода, `complete`,
`errors`, длительность сцен и отсутствие потерь событий и остановок. Успешный пилот остаётся пилотом.

Для одной плотности и одной сборки с группировкой подготовь девять JSON — A/B/C по три повтора.
Для оценки поддержки модов нужна отдельная девятка BASE/M0/A. Медианы разностей p95 считаются
внутри пар для города и фермы, отдельно при поворотах. При `inconclusive=true` повтори измерение.

```bash
./horizon bench compare --single "$AFTER" "$SERIES"/*.json
./horizon bench compare --controls "$CONTROLS"/*.json
```

Для проверки группировки одна плотность требует три повтора по пять чистых запусков — A, B и C до,
B и C после. Обе сборки Atlas должны иметь одинаковую диагностику. Для `dense` и `sparse` создай
разные каталоги `SERIES`, по 15 валидных JSON. `BEFORE` и `AFTER` — полные SHA-256 пакетов Atlas.

```bash
python3 tools/atlas_bench.py compare --before "$BEFORE" --after "$AFTER" "$SERIES"/*.json
```

- Для каждой сцены приведи FPS, p50/p95/p99 кадра, доли кадров дольше 16,67 и 33,33 мс, CPU/GPU/HUD,
  ошибки и состояние карты. Отсутствующее измерение помечай неизвестным. Не суммируй вложенные фазы и время тика с кадром.
- Считай разности p95 кадров **внутри пары**, затем медиану трёх разностей. Для Atlas ориентир C − A ≤ 1,5 мс.
  Цель группировки — уменьшить C − B на плотной ферме минимум вдвое. На разреженной рост p95 C до 5%.
  Цели p95 для HUD, сканирования и фоновой работы — 0,5 мс/кадр, 0,5 мс/тик и 0,25 мс/кадр соответственно.
- `compare` оценивает пороги для неподвижной фермы. Повороты оцени отдельно. Если разброс скрывает эффект
  или `radar_target=null`, отметь неопределённость и повтори измерение. Удержание 60 FPS проверяй отдельно
  даже при выполнении бюджета мода. [Запиши решение](EXPERIMENTS.md) и следующий шаг в локальный статус.

## Ручная проверка в тестовой копии

В `env.txt` рядом с тестовым NRO можно задать по одной точке на цифру от 0 до 9. Указать имя каталога сохранения и три абсолютные координаты. Для маршрута The Spruce City используются две строки.

```text
HORIZON_NX_TP_1=AtlasSpruce263 1537.5 82 1027.5
HORIZON_NX_TP_2=AtlasSpruce263 1529.5 -37 1016.5
```

Отправить в чат `1` или `/1` для площадки, `2` или `/2` для пещеры. Подстановка действует только в указанном одиночном сохранении до открытия для сети. Команда `/tp @s` проходит обычную проверку прав. После изменения файла перезапустить NRO.

Тестовые профили с `HORIZON_PROFILE` записывают локальный профиль в `perf/`. В виртуальной SD Ryujinx
это `sdcard/perf/`, на Lite — каталог рядом с тестовым NRO. Для досрочной остановки используй
`/profiler stop` и дождись сообщения о сохранении. При сравнении держи режим записи одинаковым.
