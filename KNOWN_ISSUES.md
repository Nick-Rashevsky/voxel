# Voxel 1.1.1 · Known limitations / Ограничения

- OpenGL (Glow) lacks wgpu acceleration for Advanced. Fallback handles returned startup errors. A driver hang or crash may require --safe-mode or --opengl.
- MONOCHROME1 and Presentation LUT Shape INVERSE together invert once. IDENTITY keeps the photometric interpretation. External presentation states and arbitrary new LUT sequences are outside this update. Inversion is limited to monochrome flat views, including projected slabs.
- Android ARM64 uses a separate test signature. An APK signed with another key cannot be updated in place. Back up all data before reinstalling. macOS arm64 is ad hoc signed, without Developer ID or notarization. Both platforms remain experimental and lack physical-device verification.
- Automated software rendering does not establish hardware performance. No quantitative comparison of DX12 and Vulkan or clinical validation was performed.

OpenGL не предоставляет аппаратный Advanced. При аварии драйвера используйте --safe-mode или --opengl. MONOCHROME1 и INVERSE дают одну инверсию. IDENTITY сохраняет трактовку фотометрии. Внешние Presentation States не применяются. Объёмный MIP не инвертируется. Аппаратные замеры FPS и клиническая валидация не проводились.

APK с другой подписью нельзя установить поверх старой версии. Сделайте резервную копию данных перед переустановкой. Для macOS нет Developer ID и нотариального заверения. См. [установку на Mac](docs/MACOS_UNSIGNED_RU.md). Физические устройства Android и Mac в этом цикле не проверялись.
