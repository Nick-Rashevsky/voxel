from pydicom import dcmwrite
from tools.beta_scp import instance
from io import BytesIO
from zipfile import ZipFile, ZIP_DEFLATED
import struct
with ZipFile('../synthetic.zip','w',compression=ZIP_DEFLATED) as z:
 for k, count in enumerate([192,96]):
  for i in range(count):
   ds=instance(i+1+1000*k)
   ds.SeriesInstanceUID='1.2.3.4.5.'+str(k+6)
   ds.FrameOfReferenceUID='1.2.3.4.9'
   ds.ImageOrientationPatient=[1,0,0,0,1,0]
   ds.ImagePositionPatient=[0,0,i*(k+1)]
   ds.PixelSpacing=[1.25,0.7]
   ds.SliceThickness=k+1
   ds.InstanceNumber=i+1
   ds.RescaleIntercept=-1024
   ds.RescaleSlope=1
   ds.RescaleType='HU'
   ds.SeriesNumber=k+1
   ds.Rows=ds.Columns=64
   ds.PixelData=b''.join(struct.pack('<H',i+1000*((x-32)**2+(y-32)**2<500)) for y in range(64) for x in range(64))
   buf=BytesIO()
   dcmwrite(buf,ds,enforce_file_format=True)
   z.writestr(f'{k}/{i:03}.dcm',buf.getvalue())
