import random
r=random.Random(15)
s=['''<svg xmlns="http://www.w3.org/2000/svg" viewBox="-355 -325 710 650">
<defs>
<linearGradient id="t" x2="1" y2="1"><stop stop-color="#ecfffe"/><stop offset="1" stop-color="#42dcd2"/></linearGradient>
<linearGradient id="l" x2="0" y2="1"><stop stop-color="#43dace"/><stop offset="1" stop-color="#137780"/></linearGradient>
<linearGradient id="r" x2="0" y2="1"><stop stop-color="#169594"/><stop offset="1" stop-color="#06394c"/></linearGradient>
<g id="c" stroke="#a2fff5" stroke-width=".55" stroke-linejoin="round"><path fill="url(#l)" d="M-21 0 0 11V35L-21 24Z"/><path fill="url(#r)" d="M21 0 0 11V35L21 24Z"/><path fill="url(#t)" d="M-21 0 0 -11 21 0 0 11Z"/></g></defs>
<g stroke="#48b6b5" stroke-width=".8" fill="none" opacity=".6">
<path stroke-dasharray="4 6" d="M-310 -150 310 175M310 -150 -310 175M0 -315V310M-207 -155V165M207 -155V165"/>
''']
for x,y in [(-310,-150),(310,175),(-310,175),(310,-150),(0,310),(0,-315),(-250,0),(250,0)]:
 s.append(f'<path d="M{x-6} {y}h12m-6 -6v12"/>')
s.append('</g>')
for k in range(8):
 y=141-k*27-(39 if k>=4 else 0)-(60 if k>=7 else 0)
 for i in range(9):
  for j in range(9):
   if k not in [3,6,7] and i<8 and j<8:continue
   x=(i-j)*23; a=y+(i+j-8)*12
   p=r.random()
   if k==7 and (i+j<4 or abs(i-j)>5 or i+j>13) and p<.65:
    if p<.32:continue
    a-=r.randrange(15,55);x+=(-1 if x<0 else 1)*r.randrange(8,50)
   b=.46+k*.069+p*.23
   if k in [3,6]:b=1.27
   s.append(f'<use href="#c" transform="translate({x} {a})" style="filter:brightness({b:.2f})"/>')
for x,y,z in [(-262,-84,.75),(248,-115,.58),(281,27,.95),(-235,92,.53),(128,-246,.46),(-151,-218,.67),(-294,43,.32),(233,108,.3)]:
 s.append(f'<use href="#c" transform="translate({x} {y}) scale({z})"/>')
open('public/assets/volume.svg','w').write(''.join(s)+'</svg>')
