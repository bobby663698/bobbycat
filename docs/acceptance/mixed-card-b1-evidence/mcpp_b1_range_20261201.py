from pathlib import Path
import os,numpy as np
from PIL import Image
p=Path(r'E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence\valid-layered')
pre=np.asarray(Image.open(p/'preview-native.png').convert('RGB'),dtype=np.int16)
a=np.asarray(Image.open(Path(os.environ['TEMP'])/'b1-default-20261201.png').convert('RGB'),dtype=np.int16)
b=np.asarray(Image.open(Path(os.environ['TEMP'])/'b1-explicit-20261201.png').convert('RGB'),dtype=np.int16)
for name,arr in [('default',a),('limited-full',b)]:
 d=arr-pre; print(name,'mean',d.mean(axis=(0,1)).tolist(),'max',int(abs(d).max()),'mae',float(abs(d).mean()))
print('different pixels',int(np.any(a!=b,axis=2).sum()),'max',int(abs(a-b).max()))
