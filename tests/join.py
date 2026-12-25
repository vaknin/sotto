#!/usr/bin/env python3
"""Tries Sotto with programs that join it, away from the real desktop: a display, a Hyprland and a
microphone of its own, the engine real or broken on purpose.

    tests/join.py target/release/sotto WAVS    (needs sway and an installed engine)

WAVS holds a.wav and b.wav: 16 kHz mono speech with a 44-byte header, of 2 to 15 seconds.
"""
import json, os, shutil, socket, subprocess, sys, tempfile, threading, time

BIN, WAVS = os.path.abspath(sys.argv[1]), os.path.abspath(sys.argv[2])
ENGINE = os.path.expanduser('~/.local/share/sotto/engine')
ONLY = sys.argv[3:]
T = tempfile.mkdtemp(prefix='sotto-', dir='/tmp')
RUN, HOME, DATA, SOCK = T + '/run', T + '/home', T + '/data', T + '/s.sock'
FRONT = {'pid': 0}  # the process of the window in front
PRESSED = []
ENV = {}
procs = []


def sh(path, text):
    open(path, 'w').write(text)
    os.chmod(path, 0o700)


def setup():
    os.makedirs(RUN + '/hypr/x', mode=0o700)
    os.makedirs(HOME + '/.local/share/sotto/engine/bin')
    e = HOME + '/.local/share/sotto/engine'
    for d in ('lib', 'models', 'qwen3.jinja'):
        os.symlink(f'{ENGINE}/{d}', f'{e}/{d}')
    # The real workers, unless the file "broken" is there; each answer takes as long as "slow" says.
    for w in ('asr-worker', 'cleanup-worker-vulkan'):
        sh(f'{e}/bin/{w}', f'''#!/usr/bin/env python3
import os, subprocess, sys, time
p = subprocess.Popen(['{ENGINE}/bin/{w}'] + sys.argv[1:], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True, bufsize=1)
print(p.stdout.readline(), end='', flush=True)
for line in sys.stdin:
    if '{w}' == 'asr-worker':
        if os.path.exists('{T}/slow'): time.sleep(float(open('{T}/slow').read()))
        if os.path.exists('{T}/broken'):
            print('{{"error":"broken on purpose"}}', flush=True); continue
    p.stdin.write(line); p.stdin.flush(); print(p.stdout.readline(), end='', flush=True)
''')
    # Speaks the file that "says" names, at the speed of speech, then is quiet until it is killed.
    sh(T + '/mic', f'''#!/usr/bin/env python3
import os, random, sys, time
pcm = open(open('{T}/says').read().strip(), 'rb').read()[44:]
out, at, start = sys.stdout.buffer, 0, time.time()
while True:
    b = pcm[at:at + 1024]
    if os.path.exists('{T}/dead'): b = bytes(1024)
    b += b''.join(random.randint(-20, 20).to_bytes(2, 'little', signed=True) for _ in range((1024 - len(b)) // 2))
    at += 1024
    out.write(b); out.flush()
    time.sleep(max(0, start + at / 32000 - time.time()))
''')
    env = dict(os.environ, XDG_RUNTIME_DIR=RUN, WLR_BACKENDS='headless', WLR_RENDERER='pixman', WLR_LIBINPUT_NO_DEVICES='1')
    for k in ('WAYLAND_DISPLAY', 'DISPLAY', 'SWAYSOCK', 'HYPRLAND_INSTANCE_SIGNATURE', 'DBUS_SESSION_BUS_ADDRESS'):
        env.pop(k, None)
    open(T + '/sway', 'w').write('xwayland disable\n')
    procs.append(subprocess.Popen(['sway', '-c', T + '/sway'], env=env, stdout=subprocess.DEVNULL, stderr=open(T + '/sway.log', 'w')))
    threading.Thread(target=hyprland, daemon=True).start()
    threading.Thread(target=hyprland_events, daemon=True).start()
    for _ in range(100):
        found = [f for f in os.listdir(RUN) if f.startswith('wayland-') and not f.endswith('.lock')]
        if found: break
        time.sleep(0.05)
    env.update(WAYLAND_DISPLAY=found[0], HOME=HOME, SOTTO_DATA=DATA, SOTTO_SOCKET=SOCK, SOTTO_MIC=f"python3 {T}/mic", SOTTO_VERBOSE='1', HYPRLAND_INSTANCE_SIGNATURE='x')
    ENV.update(env)
    return env


def hyprland():
    s = socket.socket(socket.AF_UNIX); s.bind(RUN + '/hypr/x/.socket.sock'); s.listen()
    while True:
        c, _ = s.accept()
        q = c.recv(65536).decode()
        w = {'address': '0xabc%d' % FRONT['pid'], 'class': 'Test', 'pid': FRONT['pid'], 'workspace': {'name': '1'}, 'monitor': 0, 'tags': ['terminal'], 'fullscreen': 0, 'fullscreenClient': 0}
        a = {'j/activewindow': json.dumps(w), 'j/clients': json.dumps([w]), 'j/monitors': '[]', '/locked': 'false'}.get(q, 'ok' if q.startswith('/eval') else 'no')
        if 'send_key_state' in q and "state='down'" in q:
            PRESSED.append(q)
            # The window in front takes the paste.
            if "key='code:55'" in q: subprocess.Popen(['wl-paste', '-n'], env=ENV, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        c.sendall(a.encode()); c.close()


LISTENERS = []
def hyprland_events():
    s = socket.socket(socket.AF_UNIX); s.bind(RUN + '/hypr/x/.socket2.sock'); s.listen()
    while True: LISTENERS.append(s.accept()[0])


def focus(address):
    for c in list(LISTENERS):
        try: c.sendall(f'activewindowv2>>{address}\n'.encode())
        except BrokenPipeError: LISTENERS.remove(c)  # of a Sotto that was killed


def screen(): return subprocess.run(['grim', '-t', 'ppm', '-'], env=ENV, stdout=subprocess.PIPE, check=True).stdout
def bar(): return screen() != EMPTY[0]
EMPTY = []


class Watch:
    """Looks at the screen again and again: how often Sotto's bar was on it."""
    def __enter__(self):
        self.seen, self.over = [], False
        self.t = threading.Thread(target=self.look); self.t.start(); return self

    def look(self):
        while not self.over: self.seen.append(bar())

    def __exit__(self, *_): self.over = True; self.t.join()


class Sotto:
    def __init__(self, env):
        self.env = env
        self.log = open(T + '/sotto.log', 'a')
        self.start()

    def start(self):
        self.p = subprocess.Popen([BIN, 'daemon'], env=self.env, stdout=self.log, stderr=self.log)
        procs.append(self.p)
        for _ in range(200):
            if os.path.exists(SOCK) and self('status', quiet=True): return
            time.sleep(0.05)
        raise SystemExit('Sotto did not start: ' + open(T + '/sotto.log').read())

    def __call__(self, what, quiet=False):
        try:
            s = socket.socket(socket.AF_UNIX); s.connect(SOCK); s.sendall(what.encode() + b'\n')
            return s.makefile().readline().strip()
        except OSError:
            if quiet: return ''
            raise

    def kill(self):
        self.p.kill(); self.p.wait()


class App:
    """What a program that joins does, by hand."""
    def __init__(self, wants=()):
        self.s = socket.socket(socket.AF_UNIX); self.s.connect(SOCK)
        self.say('join ' + json.dumps({'pid': os.getpid(), 'wants': list(wants)}))
        self.f = self.s.makefile()
        time.sleep(0.1)  # a key is a connection of its own, and must not come before this one

    def say(self, line): self.s.sendall(line.encode() + b'\n')

    def next(self, state, within=30):
        self.s.settimeout(within)
        try: got = json.loads(self.f.readline() or '{}')
        except TimeoutError: got = {}
        assert got.get('state') == state, f'waited for {state}, got {got or "nothing"}'
        return got

    def quiet(self, for_s):
        self.s.settimeout(for_s)
        try: raise AssertionError('not quiet: ' + self.f.readline())
        except TimeoutError: self.f = self.s.makefile()

    def close(self): self.s.shutdown(socket.SHUT_RDWR); self.s.close()


def speak(which): open(T + '/says', 'w').write(f'{WAVS}/{which}.wav')
def flag(name, words=None):
    if words is None:
        if os.path.exists(f'{T}/{name}'): os.unlink(f'{T}/{name}')
    else: open(f'{T}/{name}', 'w').write(words)
def history(id):
    out = {}
    if not os.path.exists(DATA + '/history.jsonl'): return out
    for l in open(DATA + '/history.jsonl'):
        e = json.loads(l)
        if e['id'] == id: out.update({k: v for k, v in e.items() if v or k == 'outcome'})
    return out
def sound(id): return os.path.exists(f'{DATA}/recording-{id}.s16')
def until(what, within=20):
    end = time.time() + within
    while time.time() < end:
        if what(): return
        time.sleep(0.05)
    raise AssertionError('it never came to it')


def record(sotto, app, which, seconds, stop='toggle'):
    speak(which)
    sotto('toggle')
    id = app.next('recording')['id']
    app.say(f'placed {id}')
    time.sleep(seconds)
    sotto(stop)
    return id


# ---- What has to hold ----

def the_text_goes_to_its_place_and_is_not_pasted(sotto):
    app = App()
    id = record(sotto, app, 'a', 3, 'send')
    assert app.next('writing') == {'id': id, 'state': 'writing', 'press': 'enter'}
    text = app.next('text')['text']
    assert 'button' in text and not PRESSED, (text, PRESSED)
    app.say(f'taken {id}')
    until(lambda: history(id).get('outcome') == 'sent' and sotto('status') == 'idle')
    assert not sound(id)
    app.close()


def a_second_one_is_recorded_while_the_first_is_written(sotto):
    flag('slow', '4')
    app = App()
    one = record(sotto, app, 'a', 3, 'send'); app.next('writing')
    two = record(sotto, app, 'b', 2); app.next('writing')
    assert two != one
    first, second = app.next('text'), app.next('text')
    assert (first['id'], second['id']) == (one, two) and first['text'] != second['text']
    app.say(f'taken {one}'); app.say(f'taken {two}'); app.close()


def what_fails_keeps_its_sound_and_is_tried_again(sotto):
    flag('broken', '')
    app = App()
    id = record(sotto, app, 'a', 3); app.next('writing')
    app.next('failed'); assert sound(id)
    app.say(f'again {id}'); app.next('writing'); app.next('failed'); assert sound(id)
    flag('broken')
    # Asked for again while another is being spoken: Sotto still hears every command.
    speak('b'); sotto('toggle'); two = app.next('recording')['id']; app.say(f'placed {two}')
    app.say(f'again {id}'); app.next('writing')
    time.sleep(1); assert sotto('status') == 'recording'
    sotto('toggle'); app.next('writing')
    got = {}
    for _ in range(2):
        a = app.next('text'); got[a['id']] = a['text']; app.say(f'taken {a["id"]}')
    assert 'button' in got[id] and two in got
    until(lambda: not sound(id)); app.close()


def a_program_that_starts_again_gets_what_it_missed(sotto):
    flag('slow', '1')
    app = App()
    one = record(sotto, app, 'a', 3); app.next('writing'); app.close()
    until(lambda: 'text' in history(one)); until(lambda: sotto('status') == 'idle')
    app = App([one, 12345])
    assert 'button' in app.next('text')['text']; app.next('nothing'); app.say(f'taken {one}')
    # And one that comes back while it is still being spoken, or written.
    speak('a'); sotto('toggle'); two = app.next('recording')['id']; app.say(f'placed {two}'); time.sleep(0.5); app.close()
    app = App([two]); app.next('recording'); time.sleep(2); sotto('toggle'); app.next('writing'); app.close()
    app = App([two]); app.next('writing'); assert 'button' in app.next('text')['text']
    # Not taken yet: it is told again.
    app.close(); app = App([two]); assert 'button' in app.next('text')['text']
    app.say(f'taken {two}'); app.close(); assert not PRESSED


def sotto_that_dies_while_one_is_spoken_loses_nothing(sotto):
    app = App(); speak('a'); sotto('toggle'); id = app.next('recording')['id']; app.say(f'placed {id}')
    time.sleep(3); sotto.kill(); sotto.start()
    app = App([id]); app.next('writing'); assert 'button' in app.next('text')['text']
    app.say(f'taken {id}'); app.close(); assert not PRESSED


def a_cancelled_one_and_a_quiet_one_leave_no_text(sotto):
    app = App(); speak('a'); sotto('toggle'); id = app.next('recording')['id']; app.say(f'placed {id}')
    time.sleep(1); sotto('cancel'); app.next('gone'); until(lambda: not sound(id))
    open(T + '/none', 'wb').write(b'0' * 44); open(T + '/says', 'w').write(T + '/none')
    sotto('toggle'); id = app.next('recording')['id']; app.say(f'placed {id}')
    time.sleep(2); sotto('toggle'); app.next('writing'); assert app.next('nothing')['id'] == id
    app.close()


def a_place_that_was_deleted_leaves_the_text_in_the_history(sotto):
    app = App(); id = record(sotto, app, 'a', 3); app.next('writing'); app.say(f'dropped {id}')
    until(lambda: history(id).get('outcome') == 'not pasted')
    assert 'button' in history(id)['text'] and not PRESSED; app.close()


def each_key_presses_its_own_after_the_text(sotto):
    app = App()
    for stop, press in (('toggle', ''), ('send', 'enter'), ('send-done', 'enter+done')):
        id = record(sotto, app, 'a', 2, stop)
        assert app.next('writing')['press'] == press
        app.next('text'); app.say(f'taken {id}')
    assert not PRESSED; app.close()
    for stop, mods in (('toggle', None), ('send', ''), ('send-done', '')):
        PRESSED.clear(); speak('a'); sotto('toggle'); time.sleep(2); sotto(stop)
        until(lambda: sotto('status') == 'idle')
        returns = [p for p in PRESSED if "key='code:36'" in p]
        assert "key='code:55'" in PRESSED[0] and len(returns) == (mods is not None), PRESSED
        assert not returns or f"mods='{mods}'" in returns[0], returns
    # A held key only pastes, whatever ends it.
    speak('a'); sotto('start'); time.sleep(2); PRESSED.clear(); sotto('stop')
    until(lambda: sotto('status') == 'idle'); assert len(PRESSED) == 1


def the_third_key_with_nothing_spoken_is_the_programs(sotto):
    app = App()
    sotto('send-done'); assert app.next('pressed', 2) == {'id': 0, 'state': 'pressed', 'press': 'enter+done'}
    assert sotto('status') == 'idle' and not bar()
    # The others start one there, and it is the program's too while one is still being written.
    flag('slow', '3'); id = record(sotto, app, 'a', 2, 'send'); app.next('writing')
    sotto('send-done'); app.next('pressed', 2); assert sotto('status') == 'finishing'
    app.next('text'); app.say(f'taken {id}'); until(lambda: sotto('status') == 'idle'); flag('slow')
    # In any other window it starts one, and where the program is gone.
    FRONT['pid'] = procs[0].pid; speak('a'); sotto('send-done'); assert sotto('status') == 'recording'; sotto('cancel')
    until(lambda: sotto('status') == 'idle'); app.quiet(0.5); app.close()
    FRONT['pid'] = os.getppid(); time.sleep(0.2); sotto('send-done'); assert sotto('status') == 'recording'
    assert not PRESSED


def the_bar_is_not_shown_while_the_program_shows_the_dictation(sotto):
    app = App()
    with Watch() as w:
        id = record(sotto, app, 'a', 3); app.next('writing'); app.next('text'); app.say(f'taken {id}')
    assert len(w.seen) > 10 and not any(w.seen), w.seen
    app.close()


def the_bar_is_there_whenever_the_program_does_not_show_it(sotto):
    app = App(); speak('a'); sotto('toggle'); id = app.next('recording')['id']; app.say(f'placed {id}')
    time.sleep(0.6); assert not bar()
    # He is in another window meanwhile.
    focus('0xother'); until(bar, 1); focus(f"0xabc{FRONT['pid']}"); until(lambda: not bar(), 1)
    # Its place is scrolled away.
    app.say(f'hidden {id}'); until(bar, 1); app.say(f'shown {id}'); until(lambda: not bar(), 1)
    # The microphone gives nothing: the program can't know.
    flag('dead', ''); until(bar, 4); flag('dead'); until(lambda: not bar(), 2)
    # It is closed, comes back, and is closed for good, also while the text is made.
    app.close(); until(bar, 1); app = App([id]); app.next('recording'); until(lambda: not bar(), 1)
    flag('slow', '3'); app.close(); until(bar, 1); sotto('toggle'); time.sleep(0.5); assert bar()
    app = App([id]); app.next('writing'); until(lambda: not bar(), 1); app.close(); until(bar, 1)
    until(lambda: history(id).get('outcome') == 'not pasted')


def the_bar_is_there_at_once_in_any_other_window(sotto):
    FRONT['pid'] = procs[0].pid
    app = App(); speak('a'); sotto('toggle'); until(bar, 0.5); time.sleep(2); assert bar(); sotto('cancel'); app.close()
    # And soon where a program never answers.
    until(lambda: not bar()); FRONT['pid'] = os.getppid(); app = App()
    sotto('toggle'); app.next('recording'); until(bar, 1); app.close(); assert bar()


def another_window_or_a_program_that_never_answers_is_pasted_into_as_before(sotto):
    app = App()
    FRONT['pid'] = procs[0].pid  # not above this process
    speak('a'); sotto('toggle'); time.sleep(3); sotto('toggle'); app.quiet(3)
    until(lambda: PRESSED); assert "key='code:55'" in PRESSED[0]
    until(lambda: sotto('status') == 'idle')
    PRESSED.clear(); FRONT['pid'] = os.getppid()
    sotto('toggle'); app.next('recording'); time.sleep(3); sotto('send'); app.next('writing'); app.next('gone')
    until(lambda: PRESSED); until(lambda: sotto('status') == 'idle'); app.close()


def main():
    env = setup(); bad = 0
    sotto = Sotto(env); EMPTY.append(screen()); until(lambda: LISTENERS)
    tests = [f for n, f in globals().items() if callable(f) and getattr(f, '__code__', None) and f.__code__.co_varnames[:1] == ('sotto',) and n != 'record']
    for t in tests:
        if ONLY and t.__name__ not in ONLY: continue
        flag('slow'); flag('broken'); flag('dead'); PRESSED.clear(); FRONT['pid'] = os.getppid()
        try: t(sotto); print('ok   ', t.__name__, flush=True)
        except Exception as e: bad += 1; print('WRONG', t.__name__, '-', type(e).__name__, e, 'at line', e.__traceback__.tb_next.tb_lineno, flush=True)
        sotto('cancel'); until(lambda: sotto('status') == 'idle', 40); until(lambda: not bar())
    for p in reversed(procs): p.kill()
    if bad: print('logs in', T)
    else: shutil.rmtree(T)
    sys.exit(bool(bad))


main()
