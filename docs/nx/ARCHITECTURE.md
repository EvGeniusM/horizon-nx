# Архитектура Horizon NX

Сборка Switch M состоит из исполняемого файла игры, среды Wasm и внешних пакетов модов.
Исходники игры и модов живут в разных деревьях Git. Список каталогов рабочего места задан в
[Horizon.code-workspace](../../Horizon.code-workspace). Пути ниже даны от корня игры.

## От исходников до консоли

| Компонент | Где искать | Что фиксировать при проверке |
|---|---|---|
| Игра | [build-m.sh](../../packaging/switch/build-m.sh) задаёт версию M и функции. [build.sh](../../packaging/switch/build.sh) собирает `horizon-game` → `horizon-client` с deko3d | Коммит, параметры, SHA-256 исходного NRO и манифест выпуска |
| Платформа Switch | [horizon-nx](../../crates/horizon-nx/src/) — ввод, память, частоты, выход. [Рендереры](../switch.md) | Устройство, прошивка, режим, настройки и частоты под нагрузкой |
| Моды в игре | [horizon-mod-wasm](../../crates/horizon-mod-wasm/src/) исполняет Wasm, [horizon-mod-runtime](../../crates/horizon-mod-runtime/src/) связывает хуки с игрой | Хеш среды, включённые пакеты, параметры и ошибки хуков |
| Комплект | `../horizon-mods/packages` и [штатные SHA-256](../../tools/ryujinx.py) | Хеш **каждого** установленного `.hmod`. Номер версии может совпадать у разных сборок |
| Тестовый профиль | [Ryujinx](../../tools/ryujinx.py) создаёт виртуальную SD. [Atlas Bench](../../tools/atlas_bench.py) собирает изолированный профиль | Исходный мир, фактические хеши, маршрут и идентификатор запуска |

### Исходники внешних модов

| Мод и форк | Исходники относительно `../horizon-mods/` | Задача в обёртке |
|---|---|---|
| [World Atlas](https://github.com/EvGeniusM/world-atlas-nx) | `sdk/atlas-probe` (ссылка `world-atlas`) | `atlas` |
| [AppleSkin](https://github.com/EvGeniusM/appleskin-nx) | `appleskin/native/appleskin` | `apple` |
| [Zoom](https://github.com/EvGeniusM/zoom-nx) | `zoom/native/zoom` | `zoom` |

В каждом репозитории `origin` указывает на форк, `upstream` — на исходный проект. Для Zoom достаточно
выборочной выгрузки `native/zoom` из общего репозитория. Сверяй версии и хеши по
[реестру Horizon](https://github.com/horizon-rust/horizon-mods/tree/main/mods). У AppleSkin на Switch
используется порт Wasm 0.2.3. Ветка автора с нативным кодом для этого комплекта не подходит.

По пути из таблицы проверь ветку, HEAD и локальные изменения. После пересборки сверь источник упаковки
и хеш результата. В случае Atlas проверяй также набор функций, включая `atlas-detail-128` и `benchmark`.
Если используется копия SDK для упаковки, сопоставь её с проверенным исходником.

## Как найти источник проблемы

| Симптом | Первая проверка |
|---|---|
| Собранная правка не видна | Сравнить хеши пакета в каталоге сборки, профиле и на устройстве. Проверить включение мода |
| Виден один значок, но кадр долгий | В Atlas сравнить `atlas/src/radar.rs` со счётчиками сбора и отрисовки. На хосте см. [сборщик замеров](../../crates/horizon-mod-runtime/src/atlas_bench.rs) |
| Пустая карта после смены слоя | В Atlas сопоставить `atlas/src/store.rs` и `scan.rs` с очередями чтения, сохранением и первым непустым изображением |
| Долгий выход | Начать с `game/world/saving.rs`, `game/world/integrated.rs`, `game/runtime/window_handler.rs` и `horizon-nx/src/lifecycle.rs`. Разделить сохранение, ожидание сервера и выгрузку |
| Затронута общая логика игры | [Карта кода и проверок](../architecture.md), [слои](../layers.md), [серверные уровни](../server-levels.md) |

[Порядок сборки и проверок](DEVELOPMENT.md) · [Измерения на Lite](BENCHMARKS.md)
