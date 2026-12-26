# Подпись и выпуск Voxel / Signing and publication

## Проверка скачанного выпуска / Verify before installation

Download **both** packages, manifest.json and manifest.json.sig from the same
[release](https://github.com/Nick-Rashevsky/voxel/releases). Obtain the Ed25519
public key and verifier through a trusted channel independent of the download.
Check the expected version against the version you run. Never install a lower
version. Using Python 3.11+ and OpenSSL 3, from a trusted checkout run

```bash
python3 tools/verify.py dist 1.0.0 15fd0dc738112bb20b2cd6a009be8000321954fef35c32864ef54df7727c4bb2
```

Скачайте оба файла, манифест и подпись в dist. Независимо сверьте ключ с
владельцем. Команда должна подтвердить подпись, платформы, размеры и оба хеша.
При ошибке остановитесь. SHA256SUMS.txt сам по себе не подтверждает подлинность.

## Ключ владельца

В packaging/update-keys.hex уже записан предоставленный владельцем открытый
ключ. Сверьте его с имеющимся закрытым ключом на изолированной машине.
Для **нового** ключа используйте отдельное зашифрованное хранилище вне Git
и вне каталогов синхронизации. Пример для OpenSSL 3 в новом пустом каталоге

```bash
umask 077
openssl genpkey -algorithm ED25519 -aes-256-cbc -out owner.pem
openssl pkey -in owner.pem -pubout -outform DER | tail -c 32 | od -An -tx1 | tr -d ' \n'
```

Используйте уникальную длинную парольную фразу. Храните две зашифрованные
офлайн-копии в разных местах, пароль отдельно. Проверьте восстановление
на синтетическом сообщении. Не передавайте ключ или пароль разработчику,
в CI, GitHub Secrets, логи и артефакты. Смена строки после сборки не меняет
встроенный ключ. Если ключ не совпал, остановитесь.

Плановая ротация требует переходного выпуска с двумя публичными ключами
по одному на строку. Подпишите его старым ключом, проверьте переход со старой
версии. Затем подпишите следующую версию новым ключом и удалите старый из
доверенных. Клиентам, пропустившим переход, потребуется проверенная ручная
установка. При компрометации прекратите подпись, оповестите пользователей
независимым каналом и распространите проверенный вручную клиент с новым
ключом. Не доверяйте переходу, подписанному скомпрометированным ключом.

## Действия владельца перед публикацией

1. Завершите аудит, [приёмку](ACCEPTANCE_RU.md) и проверку лицензий. Для
   следующего выпуска задайте SemVer в Cargo.toml, обновите Cargo.lock,
   добавьте в начало CHANGELOG.md секцию вида `## X.Y.Z — Desktop` с RU/EN.
   Для RC укажите суффикс, например `-rc.2`, и пометьте релиз prerelease.
2. Запускайте Desktop release candidate → Run workflow на проверенном коммите.
   Для ручного запуска workflow должен быть на основной ветке GitHub.
   До этого доступна [локальная сборка](../packaging/README.md).
   Скачайте unsigned-desktop-x64, распакуйте в dist. Запишите SHA коммита.
   Проверяйте именно распространяемую пару. Если применяете Authenticode,
   подпишите EXE до формирования окончательных размеров и хешей.
3. В изолированной среде сравните размеры и хеши обоих файлов с manifest.json
   и SHA256SUMS.txt, сверьте версию, имена и текст изменений. После одобрения
   подпишите точные байты JSON без изменений перевода строк

```bash
openssl pkeyutl -sign -inkey /secure/owner.pem -rawin -in dist/manifest.json -out dist/manifest.json.sig
```

4. Проверьте результат командой выше. Подпись — 64 байта без Base64.
   Отдельно подтвердите соответствие исходников. По GPLv3 §6(d) рядом
   с бинарниками дайте равнозначный бесплатный доступ к полным соответствующим
   исходникам именно этого коммита, включая Cargo.lock, скрипты сборки
   и установки, нужные версии не системных зависимостей и их исходников.
   Проверьте доступ без авторизации, сохранность лицензий, доступность
   зависимостей и возможность повторной сборки. Обеспечьте доступ к исходникам
   на весь срок выдачи бинарников. При недостающих материалах отложите выпуск.
5. Только после решения владельца подготовьте тег vX.Y.Z на проверенном SHA
   и GitHub Release с двумя дистрибутивами, SHA256SUMS.txt, manifest.json,
   manifest.json.sig, ссылкой на исходники, ключом, ограничениями совместимости
   и предупреждением о медицинской сертификации. Сверьте скачанные файлы
   повторно. Не перезаписывайте опубликованные версии. Для исправлений
   выпускайте новую версию. Без публичного доступа штатный клиент не сможет
   получить приватный релиз и не запрашивает токены.

## 1.1.1 · Viewer Refinement Update

Use Rust 1.96 and Cargo.lock. The corresponding source archive includes the exact GNU/NSIS,
Linux and experimental platform recipes under BUILD-SOURCES. For the offline dependency
check use the archive root and run

```bash
cargo metadata --offline --locked --format-version 1 --config 'source.crates-io.replace-with="vendored"' --config 'source.vendored.directory="vendor"' > /dev/null
```

Use the same config for offline builds. Desktop release targets x86_64-pc-windows-gnu and
x86_64-unknown-linux-gnu use jpeg-ls and opt-level 2. Package all native Linux formats
from the verified Universal payload. Experimental ARM64 builds use default features.
Android targets API 35 with minSdk 26 and a separate test signature. macOS targets
11.0+ with an ad hoc linker signature. Historical beta scripts are for fixtures and
archival reference only. Never distribute beta settings, keys or SDKs.

Sign manifest.json first. Include its raw 64-byte signature in RELEASE-SHA256SUMS.txt.
Exclude that list and its own signature from the list. Sign and verify both detached
signatures with the existing trusted key before publication.
