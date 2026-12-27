# Executed after common.py by standalone.py in a fresh test container.
token = ""


assert len(routes) == 158
res["checks"] = {}
for method, template in routes:
    target = (
        template[5:].replace(":file", "empty.txt").replace(":instanceId", "1").replace(":id", "1")
    )
    status, doc = call(target, {} if method != "GET" else None, method, False)
    res["checks"][method + " " + template] = status
res["ok"] = all(x.split("/")[0] == "401" for x in res["checks"].values())
print(json.dumps(res))
