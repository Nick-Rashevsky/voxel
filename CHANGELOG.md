# Voxel changelog

## 1.1.1 — Viewer Refinement Update

- [English](https://github.com/Nick-Rashevsky/voxel/blob/v1.1.1/RELEASE_NOTES_EN.md) • Vulkan first, graphics API selection, monochrome inversion, adaptive toolbar and independent MPR rotation.
- [Русский](https://github.com/Nick-Rashevsky/voxel/blob/v1.1.1/RELEASE_NOTES_RU.md) • Приоритет Vulkan, выбор API, инверсия, адаптивная панель и вращение MPR.

## 1.1.0 — Clinical Workflow Update

- [English](RELEASE_NOTES_EN.md) • PACS recovery and progressive retrieval, cache controls, Caliper, series drag and drop, shortcut table, grouped WBVR presets and Natural Bone.
- [Русский](RELEASE_NOTES_RU.md) • Догрузка и прогрессивное получение PACS, очистка кэша, сквозные измерения, перенос серий, справочник, группы WBVR и Natural Bone.

## 1.0.0 — Desktop

- Unified branding, About links, Windows setup and Linux Universal packaging. Signed update checks require an owner key. No changes to rendering or clinical algorithms.
- Единое название, ссылки в разделе «О программе», установщик Windows и архив Linux Universal. Для проверки подписи обновлений нужен ключ владельца. Рендеринг и клинические алгоритмы сохранены.

## 0.9.0-beta.2

## Русский

- В настройках 3D доступны Basic и Advanced. Авто учитывает возможности видеокарты. Профиль «Производительность» рассчитан на слабые GPU. Удалён экспериментальный внешний рендерер.
- В 2D и MPR можно перемещать измерение за линию, менять точки и сразу видеть результат. Delete удаляет выделенное измерение, Esc отменяет перенос, Ctrl+Z отменяет последнее изменение на текущем срезе.
- В Vault геометрия и подписи измерений исходных срезов и ортогональных MPR сохраняются в зашифрованном индексе. Вне Vault и на наклонных MPR измерения действуют в пределах сеанса.
- Добавлено обезличивание метаданных при экспорте копий DICOM. Пиксели, включая встроенные надписи, сохраняются.
- В разделе «О программе» доступны лицензии, история изменений и копирование технической информации без данных исследования.
- Статус Beta. Требуется аппаратная приёмка. Обновления из приложения пока недоступны.

## English

- Basic and Advanced are available in 3D settings. Auto uses the adapter capabilities. Performance targets low-power GPUs. The external experimental renderer has been removed.
- Drag a measurement or its handles in 2D and MPR. Delete removes the selected mark, Esc cancels a drag and Ctrl+Z undoes a change on the current slice.
- Vault saves source and orthogonal MPR annotations in its encrypted index. Non-Vault and oblique measurements last for the current session.
- DICOM export can de-identify metadata in copies. Pixel data, including any burned-in text, stays unchanged.
- About provides licenses, release notes and a way to copy technical information without study data.
- Beta build pending hardware verification. In-app updates are unavailable.
