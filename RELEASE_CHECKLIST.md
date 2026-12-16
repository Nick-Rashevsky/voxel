# Voxel 1.0.0 · действия владельца

Ни одна команда публикации не входит в автоматический аудит. Остановитесь при любом несовпадении. Не используйте файлы из предыдущего отчёта вместе с новой парой.

## До merge

- [ ] Подтвердить авторство либо право распространения и условия для PNG в platform/android/res/drawable-nodpi и assets/voxel.ico. Записать основание. Закрыть блокирующие замечания FINAL_AUDIT_REPORT.md.
- [ ] Проверить PR #1, успешный Desktop checks, зафиксировать проверенный SHA. Зафиксировать отсрочку нативной приёмки Windows. Не заявлять, что откат Windows проверен.
- [ ] Подготовить полные соответствующие исходники GPLv3 §6(d). Включить дерево точной ревизии, Cargo.lock, build.rs, packaging, tools, конфигурацию сборки, ресурсы, тексты лицензий, исходники сторонних несистемных компонентов, включая поставляемые DLL. Сохранить версии Rust и LLVM-MinGW и ссылки на точные исходники. Проверить восстановление сборки из комплекта. Для Cargo можно использовать в чистом checkout следующее.

```bash
set -euo pipefail
git archive --prefix=Voxel/ HEAD | tar -xf - -C /path/to/empty-source-dir
cd /path/to/empty-source-dir/Voxel
mkdir -p .cargo
cargo vendor --locked vendor >.cargo/config.toml
cargo metadata --offline --locked --format-version 1 >/dev/null
```

Сохранить комплект с дополнительными материалами вне дерева сборки. Обеспечить бесплатный доступ рядом с бинарниками всё время их раздачи. Автоматический архив GitHub сам по себе не подтверждает полноту.

## После отдельного решения владельца

1. Выполнить merge PR #1 с сохранением проверенного дерева, пока репозиторий закрыт. В чистом клоне выполнить команды ниже. При различии деревьев провести повторную проверку изменений. Если ветка удаляется при merge, заранее записать её SHA и подставить его вместо origin/release/1.0.0.

```bash
set -euo pipefail
git fetch origin
git diff --exit-code origin/release/1.0.0 origin/main
sha=$(git rev-parse origin/main)
git switch --detach "$sha"
printf '%s\n' "$sha"
```

2. Если нужна сборка Actions, после появления release.yml в основной ветке открыть Actions → Desktop release candidate → Run workflow → main. Для сохранившейся релизной ветки можно выбрать release/1.0.0 при том же дереве. До merge GitHub может возвращать 404. Использовать один набор из одного запуска. Вариант CLI для main приведён ниже. Сверить headSha, событие workflow_dispatch и результат success. Не запускать повторно ради получения уже проверенной пары с идентичным деревом.

```bash
gh workflow run release.yml --ref main
gh run list --workflow release.yml --event workflow_dispatch --json databaseId,headSha,status,conclusion
read -rp 'Run ID: ' run
gh run watch "$run" --exit-status
test "$(gh run view "$run" --json headSha --jq .headSha)" = "$sha"
mkdir dist
gh run download "$run" -n unsigned-desktop-x64 -D dist
```

3. Альтернатива — [локальная сборка](packaging/README.md). Зафиксировать фактическую ревизию и хеши. Проверить запуск Linux. Любая замена байтов, включая Authenticode, требует пересоздания метаданных и повторной проверки до подписи.

## Офлайн-подпись существующим ключом

На доверенной машине из корня проверенного дерева поместить четыре неподписанных файла в пустой dist. Сверить открытый ключ по независимому каналу. Использовать Bash, OpenSSL 3, Python ≥3.11. Заменить только путь к существующему зашифрованному PEM. Пароль вводить в диалоге OpenSSL. Не передавать ключ в Git, Actions, чат или каталог dist.

```bash
set -euo pipefail
umask 077
key=/secure/owner.pem
pub=15fd0dc738112bb20b2cd6a009be8000321954fef35c32864ef54df7727c4bb2
test "$(cat packaging/update-keys.hex)" = "$pub"
test "$(openssl pkey -in "$key" -pubout -outform DER | od -An -tx1 -v | tr -d ' \n')" = "302a300506032b6570032100$pub"
python3 - <<'PY'
from pathlib import Path
import hashlib, json
d = Path("dist")
raw = (d/"manifest.json").read_bytes()
m = json.loads(raw)
changes = Path("CHANGELOG.md").read_text().split("## 1.0.0 ",1)[1].split("\n## ",1)[0].strip()
rows = []
for os, suffix in [("windows","windows-x64-setup.exe"), ("linux","linux-x64.tar.zst")]:
    p = d / ("Voxel-1.0.0-" + suffix)
    if p.is_symlink() or not 0 < p.stat().st_size <= 512*1024**2:
        raise SystemExit(p.name)
    with p.open("rb") as f:
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    rows.append(dict(os=os,arch="x86_64",name=p.name,size=p.stat().st_size,sha256=digest))
expected = dict(version="1.0.0",changes=changes,artifacts=rows)
if len(raw)>65536 or raw != (json.dumps(expected,indent=2)+"\n").encode():
    raise SystemExit("manifest mismatch")
if (d/"SHA256SUMS.txt").read_bytes() != "".join(f"{r['sha256']}  {r['name']}\n" for r in rows).encode():
    raise SystemExit("checksum list mismatch")
print(json.dumps(m,ensure_ascii=False,indent=2))
PY
(cd dist && sha256sum --strict -c SHA256SUMS.txt)
```

Вручную сверить напечатанные изменения, версию, платформы, размеры и хеши с одобренной сборкой. Затем в том же сеансе подписать точные байты JSON один раз.

```bash
test ! -e dist/manifest.json.sig
openssl pkeyutl -sign -inkey "$key" -rawin -in dist/manifest.json -out dist/manifest.json.sig
test "$(wc -c <dist/manifest.json.sig)" -eq 64
python3 tools/verify.py dist 1.0.0 "$pub"
```

## Тег, открытие и публикация — только владелец

4. После проверки подписи, исходников и финального просмотра истории создать аннотированный тег на проверенном SHA. Если тег занят, остановиться. Не перемещать опубликованный тег.

```bash
git tag -a v1.0.0 "$sha" -m 'Voxel 1.0.0'
git push origin refs/tags/v1.0.0
```

5. Проверить также содержимое PR, Issues, Actions, логов и вложений, которое станет публичным. Открыть репозиторий через Settings → General → Danger Zone. Проверить без авторизации исходники, LICENSE, Issues, ссылки и доступ к полному комплекту исходников.
6. В GitHub Releases выбрать существующий тег v1.0.0, вставить RELEASE_NOTES_1.0.0.md, добавить прямую ссылку на полный комплект исходников или приложить его. Загрузить ровно два дистрибутива и три файла проверки из списка в заметках. Сначала сохранить черновик. Проверить отсутствие ключей, тестовых подписей и посторонних файлов. Опубликовать как stable/latest без prerelease только после одобрения владельца.
7. Из проверенного checkout, без токенов, скачать заново и проверить.

```bash
set -euo pipefail
repo=Nick-Rashevsky/voxel
dir=$(mktemp -d)
curl -qfsSL --proto '=https' "https://api.github.com/repos/$repo/releases?per_page=100" |
 python3 -c 'import json,sys; sys.exit(not any(r["tag_name"]=="v1.0.0" and not r["draft"] and not r["prerelease"] for r in json.load(sys.stdin)))'
for f in Voxel-1.0.0-windows-x64-setup.exe Voxel-1.0.0-linux-x64.tar.zst SHA256SUMS.txt manifest.json manifest.json.sig; do
  curl -qfsSL --proto '=https' "https://github.com/$repo/releases/download/v1.0.0/$f" -o "$dir/$f"
  cmp "dist/$f" "$dir/$f"
done
python3 tools/verify.py "$dir" 1.0.0 15fd0dc738112bb20b2cd6a009be8000321954fef35c32864ef54df7727c4bb2
(cd "$dir" && sha256sum --strict -c SHA256SUMS.txt)
```

Проверить About на 1.0.0 при отсутствии более новых выпусков. Ожидается «Новых версий нет». Для положительного сценария нужен более старый совместимый клиент с тем же доверенным ключом. На изолированной копии проверить предложение 1.0.0, отмену, загрузку, подтверждение, запуск, сохранность данных и резервного дерева. WBVR-02 без службы обновления для этого не подходит. При сбое остановить распространение, не заменять файлы под тем же тегом.
