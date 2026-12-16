# Voxel 1.0.0

## Русский

Voxel — настольный просмотрщик DICOM для локальных файлов, ZIP и PACS. Доступны связанные срезы, измерения, MPR, объёмный рендеринг Basic и Advanced и зашифрованное хранилище Voxel Vault.

В версии 1.0.0 унифицированы название приложения и раздел «О программе». Добавлены установщик Windows, универсальный архив Linux и проверка обновлений с подписью Ed25519. При запуске приложение обращается к GitHub за списком выпусков. Загрузка и установка требуют подтверждения. Клинические алгоритмы и рендеринг сохранены на уровне WBVR-02.

**Экспериментальное ПО без медицинской сертификации.** Не предназначено для самостоятельной диагностики. При экспорте обезличенных копий надписи внутри пикселей могут сохраниться. Не прикладывайте данные пациентов к обращениям в поддержку.

Перед обновлением сделайте резервную копию Vault и настроек. Сохраняйте исследования вне каталога программы. Windows 10/11 x64 — запустите установщик от обычного пользователя. Нативная приёмка Windows отложена владельцем, восстановление на Windows не подтверждено. Linux x64 — распакуйте в пустой личный каталог под HOME и запустите `./Voxel/voxel`. Для встроенной замены нужна поддержка RENAME_EXCHANGE. Пакетные установки обновляйте через менеджер пакетов.

## English

Voxel is a desktop DICOM viewer for local files, ZIP archives and PACS. It supports linked slices, measurements, MPR, Basic and Advanced volume rendering, and encrypted storage in Voxel Vault.

Version 1.0.0 unifies the application name and About screen. It introduces Windows setup, a universal Linux archive and Ed25519-signed update checks. Voxel contacts GitHub at startup to check releases. Download and installation require confirmation. Clinical algorithms and rendering remain unchanged from WBVR-02.

**Experimental software without medical certification.** Do not use it as a standalone diagnostic device. Exported copies may retain identifying text in pixels. Keep patient data out of support requests.

Back up your Vault and settings before upgrading. Keep studies outside the program directory. On Windows 10/11 x64 run setup as a regular user. The owner deferred native Windows acceptance. Windows rollback remains unverified. On Linux x64 extract into an empty private directory under HOME and run `./Voxel/voxel`. In-app replacement requires RENAME_EXCHANGE. Use your package manager for distribution packages.

## Файлы и проверка / Files and verification

- `Voxel-1.0.0-windows-x64-setup.exe`
- `Voxel-1.0.0-linux-x64.tar.zst`
- `SHA256SUMS.txt`
- `manifest.json`
- `manifest.json.sig`

Скачайте все пять файлов в dist. Независимо сверьте открытый ключ. Из доверенной копии исходников выполните проверку подписи и хешей. При любой ошибке остановитесь. Один список SHA-256 не подтверждает подлинность.

Download all five files into dist. Confirm the public key independently. Use a trusted checkout, Python 3.11+ and OpenSSL 3. Stop on any error. The checksum list alone does not establish authenticity.

```bash
python3 tools/verify.py dist 1.0.0 15fd0dc738112bb20b2cd6a009be8000321954fef35c32864ef54df7727c4bb2
(cd dist && sha256sum --strict -c SHA256SUMS.txt)
```

PowerShell · сравнить с проверенным манифестом / compare with the verified manifest

```powershell
Get-FileHash -Algorithm SHA256 -Path .\dist\Voxel-1.0.0-windows-x64-setup.exe, .\dist\Voxel-1.0.0-linux-x64.tar.zst
```

© 2026 Nick Rashevsky · GPL-3.0-only · [Исходники / Source](https://github.com/Nick-Rashevsky/voxel/tree/v1.0.0) · [Сборка / Build](https://github.com/Nick-Rashevsky/voxel/blob/v1.0.0/packaging/README.md) · [Issues](https://github.com/Nick-Rashevsky/voxel/issues)
