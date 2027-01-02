"""Give every browser revision that Playwright for Node or Python asks for a link to the installed Chrome."""
import glob, json, os
base = os.environ["PLAYWRIGHT_BROWSERS_PATH"]
chrome = os.environ["PLAYWRIGHT_CHROMIUM_EXECUTABLE_PATH"]
revs = {"chromium": set(), "chromium-headless-shell": set()}
for p in glob.glob("/usr/local/lib/node_modules/**/browsers.json", recursive=True) + \
         glob.glob("/usr/local/lib/python*/**/browsers.json", recursive=True) + \
         glob.glob("/usr/lib/python*/**/browsers.json", recursive=True):
    try:
        for b in json.load(open(p)).get("browsers", []):
            if b.get("name") in revs and b.get("revision"):
                revs[b["name"]].add(str(b["revision"]))
    except Exception:
        pass
for rev in revs["chromium"]:
    for rel in ("chrome-linux/chrome", "chrome-linux64/chrome"):
        dst = os.path.join(base, f"chromium-{rev}", rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.lexists(dst):
            os.symlink(chrome, dst)
for rev in revs["chromium-headless-shell"]:
    for rel in ("chrome-linux/headless_shell", "chrome-headless-shell-linux64/chrome-headless-shell"):
        dst = os.path.join(base, f"chromium_headless_shell-{rev}", rel)
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.lexists(dst):
            os.symlink(chrome, dst)
