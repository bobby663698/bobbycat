import json, pathlib, numpy as np
from PIL import Image
p=pathlib.Path(r'E:\MCPP\backup\BobbyCat-外部混合卡-20261124\evidence-20261125\frozen-supplement\evidence')
j=json.loads((p/'b1-bias-20261125'/'b1-bias-analysis.json').read_text(encoding='utf-8'))
for name in ('valid-layered','normal-reference'):
 d=p/name
 pre=np.asarray(Image.open(d/'preview-native.png').convert('RGB'),dtype=np.int16)
 out=np.asarray(Image.open(d/'comparison'/'export-frame.png').convert('RGB'),dtype=np.int16)
 rows=j['groups']['valid-layered']['default_png']['block_rows']
 pixels=np.concatenate([(out-pre)[z['y']:z['y']+16,z['x']:z['x']+16,:].reshape(-1,3) for z in rows])
 print(name, 'blocks',len(rows),'pixels',len(pixels),'mu_rgb',pixels.mean(axis=0).tolist(),'max',int(np.abs(out-pre).max()),'mae',float(np.abs(out-pre).mean()))

