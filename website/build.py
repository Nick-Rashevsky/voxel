from config import *
from pathlib import Path
import json
out=Path('public')
rel=repo+'/releases'
latest=rel+'/tag/v'+stable
pending=stable!=target
def file(v,n):return rel+'/download/v'+v+'/'+n
def icon(i):return f'<i aria-hidden="true" class="{i}"></i>'
def link(url,label,cls=''):return f'<a class="{cls}" href="{url}">{label}</a>'
def section(id,title):return f'<section id="{id}"><h2>{title}</h2>'
def page(ru):
 def t(a,b):return b if ru else a
 lang=t('en','ru')
 title=t('Voxel — Free Open Source DICOM Viewer for Windows and Linux','Voxel — бесплатный DICOM-просмотрщик для Windows и Linux')
 desc=t('Explore DICOM studies locally with MPR and 3D CT volume rendering. Experimental builds for macOS and Android.','Просмотр DICOM локально, MPR и трёхмерная реконструкция КТ. Экспериментальные сборки для macOS и Android.')
 url=base+t('','ru.html')
 data={'@context':'https://schema.org','@type':'SoftwareApplication','name':'Voxel','applicationCategory':'MedicalApplication','softwareVersion':stable,'operatingSystem':['Windows','Linux'],'license':repo+'/blob/main/LICENSE','offers':{'@type':'Offer','price':'0','priceCurrency':'USD'}}
 a=[f'''<!doctype html><html lang="{lang}"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1"><title>{title}</title>
<meta name="description" content="{desc}"><link rel="canonical" href="{url}">
<link rel="alternate" hreflang="ru" href="{base}ru.html"><link rel="alternate" hreflang="en" href="{base}">
<meta property="og:type" content="website"><meta property="og:title" content="{title}"><meta property="og:description" content="{desc}"><meta property="og:url" content="{url}"><meta property="og:image" content="{base}assets/social.png"><meta name="twitter:card" content="summary_large_image">
<link rel="icon" href="assets/logo.png"><script type="application/ld+json">{json.dumps(data)}</script>
<script src="assets/site.js"></script><link rel="stylesheet" href="assets/site.css"></head><body id="top">''']
 add=a.append
 nav=dict(features=t('Features','Возможности'),gallery=t('Gallery','Галерея'),downloads=t('Downloads','Загрузки'),roadmap=t('Roadmap','Развитие'),support=t('Support','Поддержка'))
 brand=link('#top','<img width="39" height="39" src="assets/logo.png" alt="">Voxel','brand')
 gh=icon('github')+'GitHub'
 license=link(repo+'/blob/main/LICENSE','GPL-3.0-only')
 issue=link(repo+'/issues',t('Report an issue','Сообщить о проблеме'))
 support=link(boosty,icon('boosty')+'Boosty')+link(donations,icon('da')+'DonationAlerts')
 add(f'''<header><div>{brand}<nav id="nav">{''.join(link('#'+k,v) for k,v in nav.items())}</nav>
<div class="tools">{link(repo,gh,'gh')}<a id="language" href="{t('ru','index')}.html" lang="{t('ru','en')}">{t('RU','EN')}</a>
<button id="theme" aria-label="{t('Light theme','Светлая тема')}" aria-pressed="false"></button>
<button id="menu" aria-expanded="false" aria-controls="nav" aria-label="{t('Menu','Меню')}">☰</button></div></div></header>
<main><div class="hero"><div class="intro">
<a class="badge" href="{latest}"><b></b>{t('Latest release','Последний релиз')} &nbsp; v{stable}　→</a>
<h1>Voxel</h1><p class="lead">{t('A modern DICOM viewer built by a physician, for physicians.','Современный DICOM-просмотрщик, созданный врачом для врачей.')}</p>
<p>{t('High-performance medical imaging, multiplanar reconstruction and interactive 3D visualization in one native application.','Высокопроизводительная визуализация медицинских изображений, мультипланарные реконструкции и интерактивная трёхмерная визуализация в одном нативном приложении.')}</p>
<div class="actions">{link('#downloads',icon('down')+t('Download Voxel','Скачать Voxel'),'primary')}{link(repo,icon('github')+t('View on GitHub','Открыть GitHub'))}</div></div>''')
 add('<div class="art">'+(f'<a href="#gallery"><img src="assets/gallery/{hero}" alt="Voxel"></a>' if hero else '<img src="assets/volume.svg" alt="" fetchpriority="high" width="710" height="650">')+'</div></div>')
 exp=t('Experimental','Экспериментальная')
 add('<div class="strip">')
 for name,i,ch,arch,pkgs in platforms:
  add(link('#'+i,icon(i)+name+(f'<small>{exp}</small>' if ch=='experimental' else '')))
 add(f'<span>{t("Open source","Открытый код")} · {license}<br>{t("Built with Rust","Написано на Rust")}</span></div>')
 status=t('In preparation','Готовится к выпуску') if pending else t('Released','Выпущено')
 changes=notes+t('RELEASE_NOTES_EN.md','RELEASE_NOTES_RU.md')
 add(f'''<section id="news"><div class="eyebrow">{t("What's new","Что нового")}　 /　 Voxel {target}　 ·　 {status}</div><h2>Clinical Workflow Update</h2><div class="grid">''')
 def item(h,p):add(f'<article><h3>{h}</h3><p>{p}</p></article>')
 item(t('PACS & local cache','PACS и локальный кеш'),t('Open complete series while the rest arrive when PACS provides a series list. Retry interrupted transfers and clear recent studies individually or together.','Если PACS передаёт список серий, откройте готовую серию до конца загрузки исследования. Доступны повторные попытки и очистка недавних исследований по одному или сразу.'))
 item(t('Caliper & drag and drop','Caliper и перенос серий'),t('Project lengths and angles onto compatible parallel slices. Measurements stay planar. Drop another series without leaving 2D, MPR, MPR+3D or 3D.','Проецируйте длины и углы на совместимые параллельные срезы. Измерения остаются плоскими. Перетаскивайте серии с сохранением режима 2D, MPR, MPR+3D или 3D.'))
 item(t('CT tissue presets','Тканевые пресеты КТ'),t('Universal LUTs and tissue presets now have separate groups. CT Bone uses Natural Bone colors with the same opacity. Several presets, including Lungs, remain experimental.','Универсальные LUT и тканевые пресеты разделены на группы. CT Bone получил палитру Natural Bone без изменения непрозрачности. Ряд пресетов, включая Lungs, остаётся экспериментальным.'))
 add('</div><p>'+t('Separate test builds exist for macOS and Android.','Для macOS и Android есть отдельные тестовые сборки.')+'</p>'+link(changes,t('Full release notes','Все изменения')+' ↗')+'</section>')
 add(section('features',nav['features'])+'<div class="grid">')
 for h,p in [
 (t('Advanced 2D viewer','Просмотр в 2D'),t('Open DICOM series from disk, ZIP or PACS. Adjust WW/WL, measure and scroll through linked slices.','Открывайте серии DICOM с диска, из ZIP и PACS. Настраивайте окно WW/WL, измеряйте и синхронно листайте срезы.')),
 (t('Multiplanar reconstruction','Мультипланарные реконструкции'),t('Navigate the study in orthogonal planes, inspect maximum intensity projections (MIP) or pair MPR with 3D.','Изучайте ортогональные срезы и проекции максимальной интенсивности (MIP) или совмещайте MPR и 3D.')),
 (t('GPU volume rendering','Объёмный рендеринг на GPU'),t('Choose Basic or Advanced, adjust the quality profile and explore CT densities with lookup tables.','Выберите Basic или Advanced, настройте профиль качества и исследуйте плотности КТ с помощью LUT.')),
 (t('Clinical workflow','Работа с исследованиями'),t('Retrieve studies from PACS and edit measurements in 2D and MPR. See the workflow changes in','Загружайте исследования из PACS и редактируйте измерения в 2D и MPR. Изменения в')+' '+link('#news','Voxel '+target)),
 ('Voxel Vault',t('Store studies locally with encryption. Export copies with identifying metadata removed. Always check pixels for embedded identifiers.','Храните исследования локально в зашифрованном виде. Удаляйте идентификаторы из метаданных при экспорте копий. Проверяйте надписи внутри снимков.')),
 (t('Cross-platform','Платформы'),t('Stable on Windows and Linux. Experimental macOS and Android builds may differ in functionality.','Стабильные версии для Windows и Linux. В экспериментальных сборках macOS и Android набор функций может отличаться.'))]:item(h,p)
 add('</div></section>'+section('gallery',nav['gallery']))
 if not any(g[-1] for g in gallery):add('<p>'+t('Screenshots will appear here after privacy review and approval.','Снимки интерфейса появятся после проверки конфиденциальности и согласования публикации.')+'</p>')
 add('<div class="gallery">')
 for en,ru1,c,d,img in gallery:
  label=t(en,ru1)
  cap=t(c,d)
  if img:
   assert (out/'assets/gallery'/img).is_file()
   add(f'<a class="photo" href="assets/gallery/{img}"><img loading="lazy" src="assets/gallery/{img}" alt="{label} — {cap}">{label}<small>{cap}</small></a>')
  else:add(f'<div>{label}<small>{cap}</small></div>')
 add(f'''</div><dialog aria-label="{nav['gallery']}"><div><button aria-label="{t('Previous','Назад')}">←</button><button aria-label="{t('Next','Вперёд')}">→</button><button aria-label="{t('Close','Закрыть')}">×</button></div><img alt=""><p aria-live="polite"></p></dialog></section>''')
 add(section('tech',t('Native performance','Нативная производительность'))+'<p>'+t('Rust and egui / eframe power the desktop app. Two rendering engines and adjustable quality profiles accommodate different GPUs. Voxel processes images locally without a required cloud service.','Десктопное приложение написано на Rust с интерфейсом egui / eframe. Два движка и профили качества позволяют адаптировать рендеринг к разным GPU. Изображения обрабатываются локально без обязательного облака.')+'</p><strong>Rust　 /　 egui + eframe　 /　 wgpu + WGSL　 /　 Vulkan · DirectX 12 · OpenGL</strong></section>')
 add(section('downloads',nav['downloads'])+'<p>'+t('Verify the package and back up settings and Vault before upgrading. Use current graphics drivers. Linux requires X11 or Wayland.','Проверьте пакет и создайте резервную копию настроек и Vault перед обновлением. Используйте актуальные драйверы графики. Для Linux нужен X11 или Wayland.')+'</p>')
 for ch in ['stable','experimental']:
  test=ch=='experimental'
  v=target if test else stable
  add('<h3 class="channel">'+(t('Experimental builds','Экспериментальные сборки') if test else t('Stable releases','Стабильные выпуски'))+'</h3>')
  if test:add('<p>'+t('Test builds may crash or lack desktop features. Use a test profile and de-identified studies only. Device compatibility and specific limitations are unconfirmed.','Возможны сбои и отличия от десктопной версии. Используйте тестовый профиль и только обезличенные данные. Совместимость с устройствами и конкретные ограничения пока не подтверждены.')+' '+issue+'</p>')
  for name,i,channel,arch,pkgs in platforms:
   if channel!=ch:continue
   add(f'<div class="platform" id="{i}"><h3>{icon(i)}{name}<small>v{v} · {arch or t("Architecture unconfirmed","Архитектура не уточнена")}</small></h3><div>')
   for label,n,en,ru2,*cmd in pkgs:
    n=n.format(v=v)
    if label=='Universal Linux':label=t(label,'Универсальный Linux')
    add('<div class="pkg"><div>'+label+('<small>'+n+'</small>' if n else '')+'</div>'+(link(file(v,n),icon('down')+t('Download','Скачать')) if n else '<small>'+t('Awaiting publication','Ожидает публикации')+'</small>')+'<details><summary>'+t('Installation','Установка')+'</summary><p>'+t(en,ru2)+(f' <code>{cmd[0]}{n}</code>' if cmd else '')+'</p></details></div>')
   add('</div></div>')
 add('<div class="links">'+link(latest,t('Release notes','Описание релиза'))+link(repo+'/blob/v'+stable+'/'+t('README.md','README_RU.md')+'#'+t('installation','установка'),t('Installation guide','Инструкция'))+link(file(stable,checks),'SHA256')+link(repo+'/tree/v'+stable,t('Source code','Исходный код'))+link(rel,t('GitHub Releases','Релизы GitHub'))+'</div></section>')
 add(section('roadmap',nav['roadmap']))
 item('Voxel '+target+' · Clinical Workflow Update',status+' · '+link('#news',t('Update overview','Обзор изменений')))
 item('Voxel 1.2.0 · 3D Toolkit Overhaul',t('Planned','В планах')+'<br><strong>'+t('Beyond visualization. Take control of the volume.','За пределами визуализации. Полный контроль над объёмом.')+'</strong><br>'+t('3D scissors, clipping planes and box, connected components, bone removal, 3D measurements and mesh export.','3D-ножницы, секущие плоскости и рамка отсечения, связные компоненты, удаление костей, 3D-измерения и экспорт сетки.'))
 item(t('Future directions','Перспективы'),t('Vascular analysis, NASCET / ECST, segmentation, volumetry, CPR, Voxel Extensions and Voxel Continuity.','Анализ сосудов, NASCET / ECST, сегментация, волюметрия, CPR, Voxel Extensions и Voxel Continuity.'))
 add('</section>'+section('open',t('Core First. Local First.','В центре — ядро и локальная работа.'))+'<p>'+t('A practicing physician builds Voxel for everyday imaging work. Local processing helps protect privacy and open code makes the viewer transparent. The desktop core is free without a required account, subscription or time limit.','Практикующий врач создаёт Voxel для повседневной работы со снимками. Локальная обработка помогает сохранять конфиденциальность, а открытый код позволяет проверить работу программы. Базовый десктопный просмотрщик бесплатен без обязательной регистрации, подписки и ограничения срока использования.')+'</p>'+license+' · '+link(repo,'GitHub')+'</section>')
 add(section('support',t('Support the project','Поддержать проект'))+'<p>'+t('Contributions are voluntary. A star or a clear bug report also helps development.','Помощь добровольна. Звезда на GitHub или подробное описание ошибки тоже помогают развитию Voxel.')+'</p><div class="actions">'+support+link(repo,'☆ '+t('Star on GitHub','Звезда на GitHub'))+issue+'</div></section></main>')
 add('<footer>'+brand+'<p>'+t('Built by a physician. For physicians.','Создан врачом. Для врачей.')+'</p><div class="links">'+link(repo,'GitHub')+license+link(rel,t('Releases','Релизы'))+issue+support+'</div><h3>'+t('Medical disclaimer','Медицинское предупреждение')+'</h3><p>'+t('Experimental version. Not intended for independent use as a certified diagnostic device. Software stability does not imply medical certification.','Экспериментальная версия. Не предназначена для самостоятельного использования в качестве сертифицированного диагностического средства. Стабильный выпуск ПО не означает медицинской сертификации.')+'</p>© 2026 Nick Rashevsky</footer></body></html>')
 (out/t('index.html','ru.html')).write_text('\n'.join(a))
page(False)
page(True)
(out/'robots.txt').write_text('User-agent: *\nAllow: /\nSitemap: '+base+'sitemap.xml\n')
(out/'sitemap.xml').write_text(f'<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9"><url><loc>{base}</loc></url><url><loc>{base}ru.html</loc></url></urlset>')
