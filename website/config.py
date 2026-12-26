repo='https://github.com/Nick-Rashevsky/voxel'
base='https://nick-rashevsky.github.io/voxel/'
stable='1.1.1'
target='1.1.1'
notes=repo+'/blob/v'+stable+'/'
boosty='https://boosty.to/nick_rashevsky'
donations='https://www.donationalerts.com/r/nick_rashevsky'
checks='RELEASE-SHA256SUMS.txt'
hero='' # relative to assets/gallery
platforms=[
('Windows','windows','stable','x64',[
('Windows 10 / 11','Voxel-{v}-windows-x64-setup.exe','Run the verified installer as a regular user. Keep the existing folder when upgrading.','Запустите проверенный установщик от обычного пользователя. При обновлении сохраните каталог установки.')]),
('Linux','linux','stable','x86-64',[
('Universal Linux','Voxel-{v}-linux-x64.tar.zst','Extract with GNU tar and zstd in an empty private folder under your home directory. Run ./Voxel/voxel.','Распакуйте через GNU tar и zstd в пустую личную папку домашнего каталога. Запустите ./Voxel/voxel.'),
('Debian / Ubuntu','voxel_{v}-1_amd64.deb','In the download folder run','В папке загрузки выполните','sudo apt install ./'),
('Fedora 43','voxel-{v}-1.x86_64.rpm','In the download folder run','В папке загрузки выполните','sudo dnf install ./'),
('Arch Linux','voxel-{v}-1-x86_64.pkg.tar.zst','In the download folder run','В папке загрузки выполните','sudo pacman -U ./')]),
('macOS','apple','experimental','Apple Silicon · macOS 11+',[('.app','Voxel-{v}-macOS-Beta1-arm64.zip','Check Mac compatibility and the source. Compare shasum -a 256 with an independent trusted checksum. Extract separately and open in Finder. For an unverified developer only, with admin approval, use Privacy & Security → Open Anyway for this copy. Stop on damage, malware, policy or hash warnings. Never disable Gatekeeper or remove quarantine. Unsigned builds lack verified publisher identity.','Проверьте совместимость Mac и источник. Сверьте shasum -a 256 с независимой доверенной суммой. Распакуйте отдельно и откройте в Finder. Только при неизвестном разработчике с разрешения администратора выберите «Конфиденциальность и безопасность» → «Всё равно открыть» для этой копии. При повреждении, угрозе, запрете или расхождении хеша остановитесь. Сохраните Gatekeeper и карантин. У неподписанной сборки издатель не подтверждён.')]),
('Android','android','experimental','ARM64 · Android 8+',[('APK','Voxel-{v}-Android-Beta1-arm64-v8a.apk','A different test signature requires a fresh install. Back up your data first. Verify compatibility, origin and checksum. Open the APK in Files. If permitted, allow installation from this source only, then revoke access. Stop on security warnings.','Тестовая подпись изменилась. Перед переустановкой сохраните данные. Проверьте источник и контрольную сумму. Откройте APK в файловом менеджере. Если политика разрешает, временно разрешите установку только из этого источника и отзовите разрешение после установки. При предупреждении об угрозе остановитесь.')])]
gallery=[
('2D Viewer','2D-просмотр','Linked slice navigation','Синхронная прокрутка срезов',''),
('MPR','MPR','Orthogonal planes','Ортогональные плоскости',''),
('MPR + 3D','MPR + 3D','Planes alongside the volume','Плоскости и объём рядом',''),
('CT Bone','КТ костей','Natural Bone palette','Палитра Natural Bone',''),
('CT Heart','КТ сердца','Angiography view','Ангиография',''),
('CT Lungs','КТ лёгких','Experimental lung preset','Экспериментальный пресет лёгких',''),
('Basic','Basic','Basic volume rendering','Базовая объёмная реконструкция',''),
('Advanced','Advanced','Advanced volume rendering','Расширенная объёмная реконструкция','')]
