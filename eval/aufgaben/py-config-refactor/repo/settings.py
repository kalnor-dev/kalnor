def load_server(text):
    raw = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, _, value = line.partition("=")
        raw[key.strip()] = value.strip().strip('"')
    return {"host": raw.get("host", "0.0.0.0"), "port": int(raw.get("port", "8080"))}


def load_client(text):
    raw = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, _, value = line.partition("=")
        raw[key.strip()] = value.strip().strip('"')
    return {"url": raw.get("url", "http://localhost"), "retries": int(raw.get("retries", "3"))}


def load_worker(text):
    raw = {}
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        key, _, value = line.partition("=")
        raw[key.strip()] = value.strip().strip('"')
    return {
        "queue": raw.get("queue", "default"),
        "threads": int(raw.get("threads", "2")),
        "debug": raw.get("debug", "false").lower() == "true",
    }
