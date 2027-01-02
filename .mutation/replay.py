import json,hashlib,subprocess as sp,os,sys,time,re,gzip
from pathlib import Path
def sha(b):return hashlib.sha256(b).hexdigest()
def key(*a):return sha(json.dumps(a,sort_keys=True,separators=(',',':')).encode())
TARGET=re.compile(r'^ +(?:Running (?:unittests )?(.+?) \(.+\)|Doc-tests (\S+))\s*$',re.M)
SUMMARY=re.compile(r'^test result: (?:ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored;',re.M)
LIST=re.compile(r'^(successes|failures):\n((?:    [^\n]+\n)+)',re.M)


def harness(text):
    targets=list(TARGET.finditer(text))
    counts=[0,0,0]
    passed,failed=[],[]
    for i,match in enumerate(targets):
        target=match[1] or 'doc/'+match[2]
        end=targets[i+1].start() if i+1<len(targets) else len(text)
        block=text[match.end():end]
        results=list(SUMMARY.finditer(block))
        if not results:
            raise ValueError('incomplete test target: '+target)
        summary=results[-1]
        sizes=list(map(int,summary.groups()))
        counts=[a+b for a,b in zip(counts,sizes)]
        sections=dict(LIST.findall(block[:summary.start()]))
        for label,size,dest in [('successes',sizes[0],passed),('failures',sizes[1],failed)]:
            if not size:
                continue
            names=[line.strip() for line in sections.get(label,'').splitlines()]
            if len(names)!=size or len(set(names))!=size:
                raise ValueError('inconsistent '+label+' in '+target)
            dest.extend(target+'::'+name for name in names)
    if not targets and SUMMARY.search(text):
        raise ValueError('test results without Cargo target')
    return counts,sorted(passed),sorted(failed)
def run(data,out):
 pkg=data['package'];base=data['base'];out.mkdir(exist_ok=True)
 def save(f,v):(out/f).write_text(json.dumps(v,sort_keys=True))
 cmd=['cargo','test','--locked','-p',pkg]
 if pkg=='openape-script':cmd+=['--tests','--examples']
 cmd+=['--','--format','pretty','--show-output']
 if pkg=='openape-daemon':
  sp.run(['cargo','build','--locked','-p','openape-script','--bin','openape-script-worker'],check=True)
  os.environ['OPENAPE_TEST_SCRIPT_WORKER']=str(Path(os.environ['CARGO_TARGET_DIR'])/'debug/openape-script-worker')
 def call(label):
  start=time.monotonic()
  p=sp.run(['timeout','-k','15s','720s',*cmd],stdout=sp.PIPE,stderr=sp.STDOUT)
  text=p.stdout.decode(errors='replace')
  (out/(label+'.gz')).write_bytes(gzip.compress(p.stdout))
  row=dict(code=p.returncode,seconds=time.monotonic()-start,log=sha(p.stdout),status='ERROR')
  if p.returncode==124:return dict(row,status='TIMEOUT')
  if '跳过：' in text:return dict(row,status='SKIP')
  try:
   counts,passed,failed=harness(text)
   row.update(tests=counts,passed=passed,failed=failed)
   if p.returncode==101 and failed and set(failed)<=set(base['passed']) and not set(passed)&set(failed):return dict(row,status='KILLED')
   if p.returncode==0 and passed==base['passed'] and counts==base['tests']:
    layout={};ms=list(TARGET.finditer(text))
    for i,m in enumerate(ms):
     name=m[1] or 'doc/'+m[2]; block=text[m.start():ms[i+1].start() if i+1<len(ms) else None]
     c,t,f=harness(block);ig=sorted(re.findall(r'^test (.+?) \.\.\. ignored(?:,.*)?$',block,re.M))
     if name in layout or f or len(ig)!=c[2]:return row
     layout[name]=key(c,t,ig)
    row.update(layout=layout)
    if layout==base['layout']:return dict(row,status='SURVIVED')
  except ValueError:pass
  return row
 control=call('control');save('control.json',control)
 if control['status']!='SURVIVED':raise ValueError('baseline mismatch')
 for raw in data['ids']:
  file,_,_,a,b,old,new=json.loads(raw);path=Path(file);src=path.read_bytes()
  assert sha(src)==data['hash'][file] and src[a:b]==old.encode()
  edit=src[:a]+new.encode()+src[b:];name=sha(raw.encode())
  try:
   path.write_bytes(edit)
   attempts=[call(name+'.1')];status=attempts[0]['status']
   if status=='KILLED':
    attempts.append(call(name+'.2'))
    if attempts[1]['status']!='KILLED' or attempts[0]['failed']!=attempts[1]['failed']:status='UNSTABLE'
   assert path.read_bytes()==edit
  finally:path.write_bytes(src)
  save(name+'.json',dict(id=raw,status=status,attempts=attempts,mutant=sha(edit)))
  print(pkg,name,status,flush=True)
if __name__=='__main__':run(json.loads(Path(sys.argv[1]).read_text()),Path(sys.argv[2]))
