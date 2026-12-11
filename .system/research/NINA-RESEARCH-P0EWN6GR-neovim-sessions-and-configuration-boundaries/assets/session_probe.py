import os, subprocess, socket, msgpack, time, select, sys, pty, fcntl, termios, struct
root=os.path.dirname(__file__); n=root+'/nvim-linux-x86_64/bin/nvim'; sock=root+'/server.sock'
env=dict(os.environ, HOME=root, XDG_CONFIG_HOME=root+'/config', XDG_DATA_HOME=root+'/data', XDG_STATE_HOME=root+'/state', XDG_CACHE_HOME=root+'/cache', LC_ALL='C.UTF-8')
for k in ('NVIM','NVIM_LISTEN_ADDRESS','VIMINIT','EXINIT','VIM','VIMRUNTIME'): env.pop(k,None)
opts={'ext_linegrid':True,'ext_multigrid':True,'ext_tabline':True,'ext_popupmenu':True,'rgb':True}
class RPC:
 def __init__(self,rd,wr): self.rd=rd; self.wr=wr; self.u=msgpack.Unpacker(raw=False,strict_map_key=False); self.id=0; self.events=[]
 def call(self,method,*args):
  self.id+=1; i=self.id; os.write(self.wr,msgpack.packb([0,i,method,list(args)],use_bin_type=True)); end=time.monotonic()+5
  while time.monotonic()<end:
   for m in self.u:
    if m[0]==1 and m[1]==i:
     return (m[2],m[3])
    if m[0]==2 and m[1]=='redraw': self.events.extend(m[2])
   if not select.select([self.rd],[],[],max(0,end-time.monotonic()))[0]: break
   data=os.read(self.rd,65536)
   if not data: raise EOFError(method)
   self.u.feed(data)
  raise TimeoutError(method)
 def ok(self,method,*args):
  e,r=self.call(method,*args)
  if e: raise RuntimeError((method,e))
  return r
 def names(self): return sorted(set(e[0] for e in self.events))
def spawn(*args,**kw): return subprocess.Popen([n,'--clean',*args],env=env,stderr=subprocess.PIPE,**kw)
def conn():
 s=socket.socket(socket.AF_UNIX); s.connect(sock); return s,RPC(s.fileno(),s.fileno())
def show(k,v): print(k,repr(v),flush=True)
p=spawn('--embed',stdin=subprocess.PIPE,stdout=subprocess.PIPE)
r=RPC(p.stdout.fileno(),p.stdin.fileno())
try:
 show('embed_pre_start_vim_did_enter',r.ok('nvim_eval','v:vim_did_enter'))
 r.ok('nvim_ui_attach',80,24,opts); show('embed_post_attach_vim_did_enter',r.ok('nvim_eval','v:vim_did_enter'))
 r.ok('nvim_exec_lua',"require('vim._core.ui2').enable({}); return true",[])
 r.ok('nvim_command','echo "PROBE_UI2"'); r.ok('nvim_command','redraw'); r.ok('nvim_eval','1')
 names=r.names(); show('embed_events_subset',[x for x in names if x in ('grid_line','win_float_pos','msg_show','cmdline_show','flush')])
 r.ok('nvim_buf_set_lines',0,0,-1,True,['unsaved']); show('embed_modified',r.ok('nvim_get_option_value','modified',{'buf':0}))
 show('embed_quit_error',r.call('nvim_command','quit')[0]); show('embed_alive_after_quit',p.poll() is None)
 r.ok('nvim_ui_detach'); show('embed_ui_count_after_detach',len(r.ok('nvim_list_uis'))); show('embed_modified_after_detach',r.ok('nvim_get_option_value','modified',{'buf':0}))
 r.ok('nvim_ui_attach',80,24,opts); show('embed_reattach_modified',r.ok('nvim_get_option_value','modified',{'buf':0}))
 p.stdin.close(); show('embed_pipe_close_exit',p.wait(timeout=5))
finally:
 if p.poll() is None: p.kill(); p.wait()
 p.stdout.close(); p.stderr.close()
p=spawn('--headless','--listen',sock,stdin=subprocess.DEVNULL,stdout=subprocess.DEVNULL)
try:
 for _ in range(100):
  if os.path.exists(sock): break
  if p.poll() is not None: raise RuntimeError(p.stderr.read())
  time.sleep(.02)
 s,a=conn(); t,b=conn()
 a.ok('nvim_exec_lua',"require('vim._core.ui2').enable({}); return true",[])
 a.ok('nvim_ui_attach',80,24,opts); b.ok('nvim_ui_attach',60,20,opts)
 show('server_two_ui_dimensions',[(x['width'],x['height']) for x in a.ok('nvim_list_uis')]); show('server_effective_size',(a.ok('nvim_get_option_value','columns',{}),a.ok('nvim_get_option_value','lines',{})))
 a.ok('nvim_buf_set_lines',0,0,-1,True,['server unsaved']); a.ok('nvim_ui_detach'); s.close()
 show('server_remaining_uis',len(b.ok('nvim_list_uis'))); show('server_modified_after_first_disconnect',b.ok('nvim_get_option_value','modified',{'buf':0}))
 show('server_quit_error',b.call('nvim_command','quit')[0]); b.ok('nvim_ui_detach'); t.close(); time.sleep(.2)
 show('server_alive_after_all_ui_disconnect',p.poll() is None)
 u,c=conn(); show('server_reattach_modified',c.ok('nvim_get_option_value','modified',{'buf':0})); c.ok('nvim_ui_attach',80,24,opts); show('server_reattach_ui_count',len(c.ok('nvim_list_uis')))
 master,slave=pty.openpty(); fcntl.ioctl(slave,termios.TIOCSWINSZ,struct.pack('HHHH',24,80,0,0))
 tenv=dict(env,TERM='xterm-256color'); tui=subprocess.Popen([n,'--clean','--server',sock,'--remote-ui'],env=tenv,stdin=slave,stdout=slave,stderr=slave); os.close(slave)
 try:
  for _ in range(100):
   if len(c.ok('nvim_list_uis'))>=2 or tui.poll() is not None: break
   if select.select([master],[],[],.02)[0]: os.read(master,65536)
  show('remote_ui_attached_count',len(c.ok('nvim_list_uis')))
  os.write(master,b'\x1b:detach\r')
  for _ in range(100):
   if tui.poll() is not None: break
   if select.select([master],[],[],.02)[0]:
    try: os.read(master,65536)
    except OSError: break
  show('remote_ui_detach_exit',tui.wait(timeout=3)); show('remote_ui_detach_server_modified',c.ok('nvim_get_option_value','modified',{'buf':0}))
 finally:
  if tui.poll() is None: tui.kill(); tui.wait()
  os.close(master)
 cmd=subprocess.run([n,'--clean','--server',sock,'--remote-expr','1+2'],env=env,capture_output=True,timeout=5); show('remote_expr',(cmd.returncode,cmd.stdout.decode().strip(),cmd.stderr.decode().strip()))
 c.ok('nvim_ui_detach'); u.close()
finally:
 if p.poll() is None: p.terminate(); p.wait(timeout=5)
 p.stderr.close()
q=subprocess.run([n,'--clean','--server',root+'/missing.sock','--remote-expr','1'],env=env,capture_output=True,timeout=5); show('missing_server',(q.returncode,q.stderr.decode().strip()))
