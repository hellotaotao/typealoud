#!/usr/bin/python3
"""Drives a VirtualBox guest from the Mac without touching its mouse or keyboard.

  /usr/bin/python3 scripts/vm-input.py out.png ACTION...    (VM=<name>, default TypeAloud-Ubuntu)

Actions run in order, then the guest's screen is saved to out.png:
  click:x,y  dbl:x,y  wheel:x,y,dz  key:ctrl+l  down:ctrl+shift+space  up:ctrl+shift+space
  text:...   wait:seconds
Coordinates are pixels of that screenshot. Needs the system Python, which VirtualBox's bindings support.
The website install check in docs/RELIABILITY_ACCEPTANCE.md uses it.
"""
import sys, os, time, subprocess
V = "/Applications/VirtualBox.app/Contents/MacOS"; N = os.environ.get("VM", "TypeAloud-Ubuntu")
os.environ.setdefault("VBOX_PROGRAM_PATH", V); os.environ.setdefault("VBOX_INSTALL_PATH", V)
sys.path[:0] = [V, V + "/sdk/bindings/xpcom/python", V + "/sdk/installer/python/vboxapi/src", V + "/sdk/installer/python"]
SC = dict(zip("abcdefghijklmnopqrstuvwxyz", "1e 30 2e 20 12 21 22 23 17 24 25 26 32 31 18 19 10 13 1f 14 16 2f 11 2d 15 2c".split()))
SC.update(tab="0f", enter="1c", space="39", esc="01", up="e0 48", down="e0 50", left="e0 4b", right="e0 4d", pgdn="e0 51", pgup="e0 49", end="e0 4f", home="e0 47",
          ctrl="1d", alt="38", shift="2a", win="e0 5b", f2="3c", f3="3d", f4="3e", f11="57", minus="0c", zero="0b")
def vb(*a): subprocess.run(["/usr/local/bin/VBoxManage", "controlvm", N, *a], check=True, capture_output=True)
def rel(c): p = c.split(); p[-1] = "%02x" % (int(p[-1], 16) | 0x80); return p
def combo(k):
    c = [SC[x] for x in k.split("+")]
    vb("keyboardputscancode", *[p for x in c for p in x.split()], *[p for x in reversed(c) for p in rel(x)])
sess = mgr = None  # mgr must stay referenced: collecting it shuts XPCOM down
def mouse():
    global sess, mgr
    if not sess:
        from vboxapi import VirtualBoxManager
        m = mgr = VirtualBoxManager(None, None); b = m.getVirtualBox(); sess = m.getSessionObject(b)
        b.findMachine(N).lockMachine(sess, m.constants.LockType_Shared)
    return sess.console.mouse
try:
    for a in sys.argv[2:]:
        k, _, v = a.partition(":")
        if k == "wait": time.sleep(float(v)); continue
        if k == "text":
            for i in range(0, len(v), 50): vb("keyboardputstring", v[i:i + 50]); time.sleep(.25)  # longer strings overflow the keyboard queue
        elif k == "key": combo(v)
        elif k == "down": vb("keyboardputscancode", *[p for x in v.split("+") for p in SC[x].split()])
        elif k == "up": vb("keyboardputscancode", *[p for x in reversed(v.split("+")) for p in rel(SC[x])])
        else:
            p = list(map(int, v.split(","))); q = mouse()
            x, y = p[0] + 1, p[1] + 1
            q.putMouseEventAbsolute(x, y, 0, 0, 0); time.sleep(.15)
            if k == "wheel": q.putMouseEventAbsolute(x, y, p[2], 0, 0)
            for _ in range({"click": 1, "dbl": 2}.get(k, 0)):
                q.putMouseEventAbsolute(x, y, 0, 0, 1); time.sleep(.08); q.putMouseEventAbsolute(x, y, 0, 0, 0); time.sleep(.08)
        time.sleep(.3)
finally:
    if sess: sess.unlockMachine()
vb("screenshotpng", os.path.abspath(sys.argv[1]))
