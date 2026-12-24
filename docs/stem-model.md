# Modell für die Stems

Die Trennung nutzt „Hybrid Transformer Demucs“ (`htdemucs`) von Meta, https://github.com/facebookresearch/demucs, MIT-Lizenz, Copyright (c) Meta Platforms, Inc. and affiliates.

- **Gelerntes:** 84 MB, lädt das Programm einmal direkt bei Meta (`dl.fbaipublicfiles.com`) und prüft die SHA-256-Summe.
- **Aufbau:** `crates/stem-separation/src/htdemucs.recipe` ist das Netz als ONNX-Datei mit Lücken. `model.rs` füllt sie mit dem Gelernten und beschreibt das Format.
- **Ausführung:** `rten`, reines Rust. Es braucht keine fremde Bibliothek und läuft auf allen Zielen.

Das Spektrum berechnet `spectrum.rs`, weil das Netz im Original dafür komplexe Zahlen benutzt, die ONNX nicht kann.

## Neu erzeugen

Nur nötig, wenn ein anderes Modell hineinsoll. Mit Python und `torch`, `demucs`, `onnx`, `onnxscript`; die Pfade sind anzupassen.

Netz als ONNX-Datei schreiben:

```python
import torch, sys, time, numpy as np
torch.manual_seed(0)
p=torch.load('/tmp/stems/w/htdemucs.th',map_location='cpu',weights_only=False)
m=p['klass'](*p['args'],**p['kwargs']); m.load_state_dict(p['state']); m.eval().float()
N=int(m.segment*m.samplerate); print("N",N)
class W(torch.nn.Module):
    def __init__(s,m): super().__init__(); s.m=m
    def forward(s,mix,spec):
        m=s.m; keep={}
        m._spec=lambda x: spec
        m._magnitude=lambda z: z
        def mask(z,x): keep['x']=x; return x
        m._mask=mask
        m._ispec=lambda z,l: torch.zeros(())
        t=m.forward(mix)
        return keep['x'],t
mix=torch.randn(1,2,N)*0.1
z=type(m)._spec(m,mix); spec=type(m)._magnitude(m,z); print(spec.shape)
ref=m(mix)
w=W(m)
with torch.no_grad():
    a,b=w(mix,spec); print(a.shape,b.shape)
    prog=torch.onnx.export(w,(mix,spec),dynamo=True,opset_version=18,input_names=['mix','spec'],output_names=['spec_out','wave_out'],external_data=False)
prog.optimize(); prog.save('/tmp/stems/w/htdemucs.onnx',external_data=False)
```

Daraus das Rezept machen:

```python
import onnx,torch,numpy as np,zipfile,struct,sys
from onnx import numpy_helper as nh
src='/tmp/stems/w/htdemucs.th'
m=onnx.load('/tmp/stems/w/htdemucs.onnx')
del m.metadata_props[:]; m.doc_string=''; del m.functions[:]
g=m.graph; g.doc_string=''; del g.metadata_props[:]; del g.value_info[:]
for n in g.node: n.doc_string=''; del n.metadata_props[:]
# short names
keep={'mix','spec','spec_out','wave_out',''}; names={}
def short(x):
    if x in keep: return x
    return names.setdefault(x,'%x'%len(names))
for n in g.node:
    n.name=''
    n.input[:]=[short(x) for x in n.input]; n.output[:]=[short(x) for x in n.output]
    assert not any(a.type==onnx.AttributeProto.GRAPH for a in n.attribute)
p=torch.load(src,map_location='cpu',weights_only=False)['state']
raw=open(src,'rb').read()
by={}
for k,v in p.items():
    h=v.numpy().astype('<f2').tobytes()
    if len(h)<64: continue
    at=raw.find(h); assert at>=0,k
    by.setdefault(v.float().numpy().tobytes(),(at,))
parts=[]
for i in g.initializer:
    a=nh.to_array(i); i.name=short(i.name); i.doc_string=''; del i.metadata_props[:]
    b=a.tobytes(); 
    if a.dtype!=np.float32: continue
    if b in by: parts.append((b,by[b][0],len(b)//4,1))
    elif a.ndim==2 and a.T.copy().tobytes() in by:
        parts.append((b,by[a.T.copy().tobytes()][0],a.shape[0],a.shape[1]))
onnx.checker.check_model(m)
out=m.SerializeToString(deterministic=True)
res=b'';pos=0;found=[]
for b,at,r,c in parts:
    o=out.find(b,pos); assert o>=0; pos=o; 
    res+=struct.pack('<I',o-(found[-1] if found else 0))+out[(found[-1] if found else 0):o]+struct.pack('<III',at,r,c); found.append(o+len(b)); pos=o+len(b)
res+=struct.pack('<I',len(out)-found[-1])+out[found[-1]:]
open('/tmp/stems/w/htdemucs.recipe','wb').write(res); open('/tmp/stems/w/small.onnx','wb').write(out)
import zlib; print(len(out),len(res),len(zlib.compress(res,9)),len(parts),len(g.node))
```

## Vergleich mit dem Original

`cargo run --release -p stem-separation --example separate -- <Ordner> <song.f32> <stems.f32>` trennt eine Datei mit rohen Samples. `demucs.apply.apply_model(..., shifts=0, overlap=0.25)` liefert dasselbe Ergebnis. Zuletzt geprüft mit 25 s künstlicher Musik: größte Abweichung 0,0014 bei einer mittleren Lautstärke (RMS) von 0,12, 12 s Rechenzeit auf vier Kernen, 1 GB Speicher.
