"""Tira os prints do README na janela de verdade. Os PNGs saem no log, em base64."""
import base64, ctypes, io, os, random, re, shutil, subprocess, time
from ctypes import wintypes as w
from pathlib import Path
import pyautogui as ui
from PIL import ImageGrab

ui.PAUSE = 0.05
ui.FAILSAFE = False
u = ctypes.windll.user32
u.FindWindowW.restype = u.FindWindowExW.restype = w.HWND
u.FindWindowExW.argtypes = [w.HWND, w.HWND, w.LPCWSTR, w.LPCWSTR]
u.SetWindowPos.argtypes = [w.HWND, w.HWND] + [ctypes.c_int] * 4 + [w.UINT]
GUI = str(Path("target/release/becopy-gui.exe").resolve())
os.environ["LOCALAPPDATA"] = r"C:\BeCopyData"
DATA = Path(r"C:\BeCopyData\becopy")
DEST = "D:\\Backup" if shutil.disk_usage("C:\\") and os.path.exists("D:\\") else "C:\\Backup"

def resolution():
    class Mode(ctypes.Structure):
        _fields_ = [("name", w.WCHAR * 32), ("spec", w.WORD), ("driver", w.WORD), ("size", w.WORD),
                    ("extra", w.WORD), ("fields", w.DWORD), ("pos", w.LONG * 2), ("orient", w.DWORD),
                    ("fixed", w.DWORD), ("a", w.SHORT * 5), ("form", w.WCHAR * 32), ("log", w.WORD),
                    ("bpp", w.DWORD), ("width", w.DWORD), ("height", w.DWORD), ("rest", w.DWORD * 10)]
    m = Mode(); m.size = ctypes.sizeof(Mode)
    m.fields, m.width, m.height = 0x180000, 1920, 1080
    print("resolução:", u.ChangeDisplaySettingsW(ctypes.byref(m), 0), ui.size())

def windows(cls):
    found, h = [], None
    while h := u.FindWindowExW(None, h, cls, None):
        if u.IsWindowVisible(h): found.append(h)
    return found
def title(h):
    b = ctypes.create_unicode_buffer(200); u.GetWindowTextW(h, b, 200); return b.value
def wait(cls, test=lambda t: True, limit=60):
    end = time.time() + limit
    while time.time() < end:
        for h in windows(cls):
            if test(h): return h
        time.sleep(0.03)
    print("NÃO APARECEU", cls, [(title(h), rect(h)) for h in windows(cls)]); shot("falha"); raise SystemExit(1)
def rect(h):
    r = w.RECT(); u.GetWindowRect(w.HWND(h), ctypes.byref(r)); return r.left, r.top, r.right, r.bottom
def place(h, x, y):
    u.SetWindowPos(h, None, x, y, 0, 0, 0x0001 | 0x0004); time.sleep(0.3)
def click(h, x, y, **k):
    a, b, *_ = rect(h); ui.click(a + x, b + y, **k)
def tall(n): return lambda h: abs(rect(h)[3] - rect(h)[1] - n) < 12
def shot(name, h=None, away=True):
    if away: ui.moveTo(1900, 1000); time.sleep(0.25)
    im = ImageGrab.grab(rect(h) if h else None)
    b = io.BytesIO(); im.save(b, "PNG")
    print(f"@@{name} {im.size}")
    t = base64.b64encode(b.getvalue()).decode()
    for i in range(0, len(t), 4000): print("@" + t[i:i + 4000])
    print("@@fim", flush=True)

def make():
    r = random.Random(7)
    def f(p, n):
        p = Path(p); p.parent.mkdir(parents=True, exist_ok=True); p.write_bytes(r.randbytes(n))
    for k, n in enumerate((720, 640, 810, 560, 690, 750, 600, 580), 1):
        p = Path(rf"C:\Fotos\2025\video{k}.mp4"); p.parent.mkdir(parents=True, exist_ok=True)
        with open(p, "wb") as o:
            for _ in range(n // 10): o.write(os.urandom(10_000_000))
    for i in range(1, 121): f(rf"C:\Fotos\2025\praia\IMG_{i:04}.jpg", r.randrange(1_500_000, 6_000_000))
    for i in range(1, 61): f(rf"C:\Projetos\loja\src\tela{i}.ts", r.randrange(900, 40_000))
    for i in range(700): f(rf"C:\Projetos\loja\node_modules\pacote{i % 90}\arquivo{i}.js", r.randrange(500, 60_000))
    for i in range(300): f(rf"C:\Projetos\modelos\.venv\Lib\site-packages\lib{i % 30}\m{i}.py", r.randrange(500, 60_000))
    Path(r"C:\Projetos\loja\package.json").write_text("{}")
    Path(r"C:\Projetos\modelos\.venv\pyvenv.cfg").write_text("home = C:\\Python")
    f(r"C:\Projetos\modelos\treino.py", 9000)
    f(r"C:\Documentos\contratos.pdf", 30_000_000)
    now = int(time.time()); day = 86400
    rows = [(now - 5400, "copy", "done", 1284, 0, 0, 8_260_000_000, 41.2, r"C:\Projetos", DEST),
            (now - day - 9000, "move", "failed", 1204, 0, 3, 21_400_000_000, 190.0, r"C:\Downloads", r"D:\Arquivo"),
            (now - 2 * day - 3000, "clean", "done", 51200, 0, 0, 1_120_000_000, 12.0, r"C:\Projetos", ""),
            (now - 3 * day - 20000, "copy", "cancelled", 12, 0, 0, 940_000_000, 9.0, r"C:\Filmes", "E:\\")]
    DATA.mkdir(parents=True, exist_ok=True)
    (DATA / "history.tsv").write_bytes("".join(
        f"{t}\t{a}\t{o}\t{n}\t{s}\t{x}\t{b}\t{e}\t1\t{d}\t{c}\n" for t, a, o, n, s, x, b, e, c, d in rows).encode())

def network(m):
    """Também serve de teste no Windows de verdade: busca, senha, cópia, seletor de pasta."""
    click(m, 70, 144); time.sleep(3); shot("net-found", m)
    click(m, 300, 202, clicks=2, interval=0.05); time.sleep(0.8)
    ui.write("segredo", interval=0.02); ui.press("enter"); time.sleep(2); shot("net-root", m)
    click(m, 300, 226, clicks=2, interval=0.05); time.sleep(1.5); shot("net-2025", m)
    click(m, 300, 202, clicks=2, interval=0.05); time.sleep(1.5)
    click(m, 400, 740); ui.hotkey("ctrl", "a"); ui.write("C:\\Recebidos", interval=0.02)
    click(m, 300, 202); time.sleep(0.4); shot("window-network", m)
    click(m, 815, 740); time.sleep(6)
    a = {p.name: p.read_bytes() for p in Path(r"C:\Fotos\2025\praia").iterdir()}
    got = Path(r"C:\Recebidos\praia")
    print("andamento: cópia pela rede", got.exists() and {p.name: p.read_bytes() for p in got.iterdir()} == a)
    server.kill(); server.wait()
    click(m, 398, 115); time.sleep(0.4)
    click(m, 853, 173); time.sleep(0.4); click(m, 853, 227); time.sleep(0.8)
    click(m, 550, 282); ui.write("segredo", interval=0.02); ui.press("enter"); time.sleep(1.5)
    for i, folder in enumerate((r"C:\Fotos", r"C:\Projetos\loja", r"C:\Documentos")):
        click(m, 280, 740); time.sleep(3)
        if i == 0: shot("net-dialog", away=False)
        ui.write(folder, interval=0.02); time.sleep(0.5); ui.press("enter"); time.sleep(1.5)
        if (DATA / "network.tsv").read_text(encoding="utf-8").count("folder") <= i:
            ui.press("enter"); time.sleep(1.5)
    shot("window-share", m); shot("net-tela")
    text = (DATA / "network.tsv").read_text(encoding="utf-8")
    print("andamento:", re.sub(r"password\t.*", "password ok", text))
    os.environ["BECOPY_PASSWORD"] = "segredo"
    exe = GUI.replace("-gui", "")
    for args in (["network"], ["network", "list", "notebook.becopy"], ["network", "list", "127.0.0.1/Fotos"]):
        r = subprocess.run([exe, *args], capture_output=True, encoding="utf-8")
        print("andamento:", args, r.returncode, repr(r.stdout + r.stderr))

resolution()
print("livre:", {d: shutil.disk_usage(d).free // 10**9 for d in ("C:\\", "D:\\") if os.path.exists(d)}, DEST)
make()
os.environ["COMPUTERNAME"] = "SALA"
os.environ["BECOPY_PASSWORD"] = "segredo"
server = subprocess.Popen([GUI.replace("-gui", ""), "network", "serve", r"C:\Fotos", r"C:\Documentos", r"C:\Projetos", "--password"])
os.environ["COMPUTERNAME"] = "NOTEBOOK"
subprocess.Popen([GUI, r"C:\Fotos", r"C:\Projetos"])
m = wait("becopy-main"); time.sleep(1); place(m, 200, 100)
for name, y in (("history", 108), ("clean", 180), ("tools", 216), ("options", 252), ("tray", 288)):
    click(m, 70, y); time.sleep(0.6); shot("window-" + name, m)
network(m)
click(m, 70, 72); time.sleep(0.4)
click(m, 400, 356); ui.write(DEST, interval=0.02); time.sleep(0.4); ui.press("esc"); time.sleep(0.2)
click(m, 230, 458); time.sleep(0.3); shot("window-main", m)
click(m, 280, 415)
c = wait("becopy-copy", tall(316)); time.sleep(0.5); shot("window-packages", c)
click(c, 200, 165)
c = wait("becopy-copy", tall(494)); time.sleep(0.5)
click(c, 120, 190); ui.keyDown("shift"); click(c, 120, 240); ui.keyUp("shift"); ui.press("delete")
time.sleep(0.4); shot("window-review", c)
click(c, 330, 461)
pct = lambda n: lambda h: (g := re.match(r"(\d+)%", title(h))) and int(g[1]) >= n
c = wait("becopy-copy", pct(3)); place(c, 1200, 100)
subprocess.run([GUI, "--copy", DEST, r"C:\Documentos"])
q = wait("becopy-copy", tall(174)); time.sleep(0.4); shot("window-queue", q); place(q, 200, 890)
c = wait("becopy-copy", pct(40)); shot("window-progress", c, away=False)
click(c, 218, 362); time.sleep(0.4); click(c, 100, 456); time.sleep(0.1); click(c, 450, 570); time.sleep(0.6); print("andamento:", title(c)); shot("window-files", c)
time.sleep(4); shot("tela")
