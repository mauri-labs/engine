При изменении возможностей SDK обновляйте соответствующие строки и журнал в docs/feature-parity.md. Укажите, на каких платформах проверено поведение, и ссылку на тест или воспроизводимый результат. Для новой функции без подходящей строки добавьте ID. При смене базовой версии Unity/Godot обновите docs/feature-reference.tsv через qa/feature-index.py и разберите новые темы.

## Release policy

Until the first Mauri portal beta, use pinned Git revisions for development. Keep existing releases. Do not publish new public packages or create release tags that trigger publication. Source changes, tests and ordinary commits may continue. Keep this project independently buildable and verify affected consumer contracts.

Use the pinned mauri-labs/multiplayer-sdk wire crate for optional multiplayer transport. Keep the renderer independent of either deployed service.

## Создание сцен и моделей

Сначала поддерживайте создание и проверку сцен ИИ-агентами через общие команды CLI и MCP. Дайте человеку игровой предпросмотр. Приоритеты описаны в docs/agent-authoring.md.

Для подходящей параметрической геометрии используйте отдельную Forma по docs/forma.md. Сохраняйте автономный рецепт в sources, импортируйте через CLI import или MCP asset_import и проверяйте итоговый GLB в игре. Студийное PNG помогает оценить форму. Скелет, веса, деформации и совместимость анимаций проверяйте отдельно. Для сложной органики и рига используйте подходящий редактор. Сохраняйте Forma необязательной зависимостью инструментов автора. Не включайте её код, бинарники и приватные ресурсы в SDK или клиент.

Before first launch, replace changed contracts across producers, consumers, tests and documentation in one change. Remove obsolete formats, aliases and migration readers. Revisit compatibility after launch.

## Поллинг запрещён

Во всех частях Mauri запрещено повторно запрашивать состояние в ожидании изменений. Запрет действует на клиенты, сервисы, очереди, игры, SDK и фоновые задачи. Он включает long polling, циклы с паузами, редкие страховочные сверки и опрос при недоступности событий. Увеличение интервала не решает проблему.

Используйте подписку и адресные события владельца, внутри процесса — уведомление о готовности. Для восстановления нужны курсор и воспроизведение либо разовый снимок после подписки. При потере достоверности прав закройте доступ. Для уже известного срока ставьте одноразовый таймер на действие. Keepalive и игровой тик не должны запускать опрос. В простое без событий и наступивших сроков должно быть ноль запросов за изменениями. Проверяйте потерю последнего события и перезапуск. Существующий поллинг — дефект, его нельзя воспроизводить или расширять.
