from pathlib import Path
import os,numpy as np
from PIL import Image
p=Path(r'E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence\valid-layered\preview-native.png')
a=np.asarray(Image.open(p).convert('RGB'),dtype=np.int16)
for name in ('709','601'):
 b=np.asarray(Image.open(Path(os.environ['TEMP'])/f'b1-{name}-20261201.png').convert('RGB'),dtype=np.int16); d=b-a
 print(name, 'mean',d.mean(axis=(0,1)).tolist(),'max',int(abs(d).max()),'mae',float(abs(d).mean()))
