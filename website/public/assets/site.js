const root=document.documentElement
root.classList.add('js')
try{
 const locale=localStorage.lang || (navigator.language.startsWith('ru')?'ru':'en')
 if(root.lang==='en' && locale==='ru' && !location.pathname.endsWith('index.html'))location.replace('ru.html'+location.hash)
 if(localStorage.theme==='light')root.classList.add('light')
}catch{}
document.addEventListener('DOMContentLoaded',()=>{
 const get=id=>document.getElementById(id)
 const theme=get('theme'),language=get('language'),menu=get('menu'),nav=get('nav')
 language.onclick=()=>{
  language.hash=location.hash
  try{localStorage.lang=language.lang}catch{}
 }
 theme.setAttribute('aria-pressed',root.classList.contains('light'))
 theme.onclick=()=>{
  const light=root.classList.toggle('light')
  theme.setAttribute('aria-pressed',light)
  try{localStorage.theme=light?'light':'dark'}catch{}
 }
 function toggle(open){
  nav.classList.toggle('open',open)
  menu.setAttribute('aria-expanded',open)
 }
 menu.onclick=()=>{toggle(!nav.classList.contains('open'));if(nav.classList.contains('open'))nav.firstChild.focus()}
 document.addEventListener('click',e=>{if(e.target!==menu)toggle(false)})
 document.addEventListener('keydown',e=>{
  if(e.key==='Escape' && nav.classList.contains('open')){toggle(false);menu.focus()}
 })
 const photos=[...document.querySelectorAll('.photo')],box=document.querySelector('dialog')
 if(!box || !photos.length)return
 let index
 function show(i){
  index=(i+photos.length)%photos.length
  const p=photos[index],img=box.querySelector('img')
  img.src=p.href
  img.alt=p.querySelector('img').alt
  box.querySelector('p').textContent=img.alt
  if(!box.open)box.showModal()
 }
 photos.forEach((p,i)=>p.onclick=e=>{e.preventDefault();show(i)})
 const [prev,next,close]=box.querySelectorAll('button')
 prev.onclick=()=>show(index-1)
 next.onclick=()=>show(index+1)
 close.onclick=()=>box.close()
 box.onkeydown=e=>{
  if(e.key==='ArrowLeft')prev.click()
  if(e.key==='ArrowRight')next.click()
 }
})
