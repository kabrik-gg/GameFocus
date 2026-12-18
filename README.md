# GameFocus

Утилита для Windows x64 на Rust и Tauri v2. Ограничивает фоновые приложения во время игр и возвращает систему в исходное состояние после выхода.

## Возможности

- Поиск и отслеживание игр (Steam, Epic, GOG, Riot, Ubisoft, Battle.net, EA App, Xbox, Game Bar, база Discord, полноэкранный Direct3D) с индивидуальными профилями и правилами на игру.
- Управление фоном: приоритет CPU (`EcoQoS` / `BelowNormal` / `Idle` / `Suspend`), дисковый I/O, приоритет памяти (`Very Low`), `SmartTrim`, изоляция по ядрам `CPU Sets` (P-Core / E-Core / CCD), `Work-to-Game Freeze` с мгновенной разморозкой по `Alt+Tab`, заморозка фоновых окон с высоким VRAM и `ProBalance` вне игр.
- Защита во время игры: процессы со звуком и микрофоном (`WASAPI`), системные процессы, античиты, каталог игры и безопасное ограничение служб `Session 0` без заморозки.
- Телеметрия и защита от фризов: ETW-мониторинг трафика и кадров (`Ping Guard` и `Stutter Guard`), график FPS / 1% Low и статистика сессий.
- Системные опции: схема питания, таймер `0.5 мс`, очистка `Standby RAM`, режим «Не беспокоить», приоритет dGPU, сетевой QoS (`DSCP 46`), пауза живых обоев (`Wallpaper Engine` / `Lively`), настройка частоты экрана и доп. мониторов, ограничение торрент-клиентов (`qBittorrent`, `Transmission`, `uTorrent`), диагностика ПК и проверка обновлений.

## Требования

- Windows 10/11 x64 с Microsoft Edge WebView2 Runtime.
- Права администратора для управления приоритетами, ETW, службами Windows и QoS.

## Установка

Скачайте `GameFocus_Setup_*.exe` из GitHub Releases. Перед запуском сверьте хэш установщика с `SHA256SUMS.txt` из того же релиза.

```powershell
Get-FileHash .\GameFocus_Setup_*.exe -Algorithm SHA256
```

Если выпуск отмечен как неподписанный, Windows может показать «Неизвестный издатель». Контрольная сумма позволяет проверить целостность скачанного файла.

## Сборка из исходников

Сборка релизного бинарника:

```powershell
cargo build --release --bin GameFocus
```

Запуск тестов и линтера:

```powershell
cargo test --workspace
cargo clippy --workspace --all-targets -- -W clippy::all -A clippy::missing_safety_doc -D warnings
```

## Удаление

Через стандартный раздел «Приложения и возможности» Windows или повторным запуском установщика.
