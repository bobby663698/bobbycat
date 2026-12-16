from pathlib import Path
import os,json,numpy as np
from PIL import Image
p=Path(r'E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence')
a=np.asarray(Image.open(p/'valid-layered'/'preview-native.png').convert('RGB'),dtype=np.int16)
b=np.asarray(Image.open(Path(os.environ['TEMP'])/'b1-444-roundtrip-20261201.png').convert('RGB'),dtype=np.int16)
d=b-a
j=json.loads((p/'b1-bias-20261125'/'b1-bias-analysis.json').read_text(encoding='utf-8'))
rows=j['groups']['valid-layered']['default_png']['block_rows']
q=np.concatenate([d[z['y']:z['y']+16,z['x']:z['x']+16,:].reshape(-1,3) for z in rows])
print('whole frame mean',d.mean(axis=(0,1)).tolist(),'max',int(abs(d).max()),'mae',float(abs(d).mean()))
print('102 blocks mean',q.mean(axis=0).tolist(),'max',int(abs(q).max()),'mae',float(abs(q).mean()))

