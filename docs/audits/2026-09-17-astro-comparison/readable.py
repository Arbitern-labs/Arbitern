import re,sys,pathlib
p=pathlib.Path(sys.argv[1])
sections=re.split(r'(?=^=== FUNCTION)',p.read_text(),flags=re.M)
out=[]
for s in sections:
 s=s.split('\nBOILERPLATE',1)[0]
 pool={int(m[1]):m[2] for m in re.finditer(r'^\s+(\d+): (.+)$',s,flags=re.M)}
 title=s.splitlines()[0] if s.startswith('===') else '=== MODULE ==='
 out.append(title)
 for line in s.splitlines():
  m=re.search(r'@\s*(\d+) : (?:[0-9a-f]{2}\s+)+([A-Z]\w.*)',line)
  if not m:continue
  op=m[2]
  if re.match(r'(GetNamed|SetNamed|DefineNamed|LdaConstant|ThrowReference|LdaGlobal|CreateClosure)',op):
   i=re.search(r'\[(\d+)\]',op)
   if i:
    val=pool.get(int(i[1]),'?')
    val=re.sub(r'^0x[\da-f]+ ','',val)
    op+=' // '+val
  out.append(m[1].rjust(5)+' '+op)
path=p.with_suffix('.readable.txt');path.write_text('\n'.join(out)+'\n');print(path)
