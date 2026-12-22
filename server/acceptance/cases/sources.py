# Executed after common.py by standalone.py in a fresh test container.

import re, subprocess

res = {"ok": False, "packages": []}
for i, pkg in [(0, "is-number@7.0.0"), (1, "pyfiglet==1.0.2"), (2, "sl")]:
    item = {"package": pkg, "ok": False}
    res["packages"].append(item)

    def check():
        if i == 0:
            for mod in Path("/tmp/ql-test-global").rglob("node_modules/is-number"):
                if ".pnpm/" in str(mod) or not mod.is_dir():
                    continue
                return (
                    subprocess.run(
                        [
                            "node",
                            "-e",
                            "if(!require(process.argv[1])('17')||require(process.argv[1]+'/package.json').version!=='7.0.0')process.exit(1)",
                            str(mod),
                        ],
                        capture_output=True,
                    ).returncode
                    == 0
                )
            return False
        if i == 1:
            return (
                subprocess.run(
                    [
                        "python3",
                        "-c",
                        'import pyfiglet;assert pyfiglet.__version__=="1.0.2" and pyfiglet.figlet_format("123").strip()',
                    ],
                    capture_output=True,
                ).returncode
                == 0
            )
        return (
            b"Status: install ok installed"
            in subprocess.run(["dpkg-query", "-s", pkg], capture_output=True).stdout
        )

    try:
        assert not check()
        if i == 2 and pkg == "sl":
            c = http.client.HTTPConnection("127.0.0.1", 5700, timeout=10)
            c.request(
                "PUT",
                "/api/system/config/linux-mirror",
                json.dumps({"linuxMirror": "https://deb.debian.org/debian"}),
                {
                    "Authorization": "Bearer " + token,
                    "X-Platform": "desktop",
                    "Content-Type": "application/json",
                },
            )
            r = c.getresponse()
            res["mirrorSubmission"] = [r.status, len(r.read())]
            c.close()
            for count in range(280):
                if any(Path("/var/lib/apt/lists").glob("*Packages*")) and not any(
                    p.read_text().strip() == "apt-get"
                    for p in Path("/proc").glob("[0-9]*/comm")
                    if p.exists()
                ):
                    break
                time.sleep(0.5)
            res["indexFiles"] = len(list(Path("/var/lib/apt/lists").glob("*Packages*")))
            assert res["indexFiles"] > 0
        key = call("dependencies", [dict(name=pkg, type=i)], "POST")[0]["id"]
        for step in ["install", "remove"]:
            if step == "remove":
                call("dependencies", [key], "DELETE")
            for _ in range(400):
                row = db.execute("select status,log from Dependences where id=?", (key,)).fetchone()
                if not row or (step == "install" and row[0] in (1, 2)) or row[0] == 4:
                    break
                time.sleep(0.4)
            item[step] = [row[0] if row else None, check()]
            if (step == "install" and (not row or row[0] != 1 or not item[step][-1])) or (
                step == "remove" and (row or item[step][-1])
            ):
                if row:
                    item["log"] = re.sub(r"https?://\S+", "[url]", row[1][-650:])
                raise ValueError(step)
        item["ok"] = True
    except Exception as e:
        item["exception"] = type(e).__name__ + str(e)[:120]
res["ok"] = all(i["ok"] for i in res["packages"])
print(json.dumps(res))
