"""Send N requests with the shape of real traffic, one after another, and
print one JSON line each: time to first streamed token and end to end.

Usage: measure.py BASE_URL MODEL N PROMPT_WORDS MAX_TOKENS TAG
The shape is the protocol's (README): streaming /v1/completions, a prompt
of PROMPT_WORDS words that starts with its own number (no shared first
cache block), exactly MAX_TOKENS output tokens, temperature 0. The first
line is the first request the pod answered after Ready (the probe's own
requests aside).
"""
import http.client
import json
import sys
import time
import urllib.parse

base, model, n, words, gen, tag = sys.argv[1:7]
n, words, gen = int(n), int(words), int(gen)
W = ("platform service cluster node pod container model token request latency "
     "budget quota tenant region zone spot capacity scheduler queue kernel memory "
     "block policy cost alert probe rollout canary release image digest chart "
     "value secret network ingress volume storage disk metric trace span log "
     "event signal error retry backoff timeout drain taint label selector owner").split()
u = urllib.parse.urlparse(base)
for i in range(n):
    prompt = f"Request {tag}-{i}. " + " ".join(W[(i * 7 + j) % len(W)] for j in range(words))
    body = json.dumps({
        "model": model, "prompt": prompt, "max_tokens": gen, "min_tokens": gen,
        "ignore_eos": True, "temperature": 0, "stream": True,
        "stream_options": {"include_usage": True},
    })
    r = {"tag": tag, "i": i, "code": 0, "ttft": None, "e2e": None, "prompt_tokens": None}
    t0 = time.perf_counter()
    try:
        c = http.client.HTTPConnection(u.hostname, u.port or 80, timeout=300)
        c.request("POST", "/v1/completions", body, {"Content-Type": "application/json"})
        resp = c.getresponse()
        r["code"] = resp.status
        while resp.status == 200:
            line = resp.readline()
            if not line:
                break
            if not line.startswith(b"data:") or line.startswith(b"data: [DONE]"):
                continue
            d = json.loads(line[5:])
            if r["ttft"] is None and d.get("choices") and d["choices"][0].get("text"):
                r["ttft"] = round(time.perf_counter() - t0, 3)
            if d.get("usage"):
                r["prompt_tokens"] = d["usage"].get("prompt_tokens")
        c.close()
    except Exception as e:  # noqa: BLE001 - recorded, not raised
        r["error"] = repr(e)[:200]
    r["e2e"] = round(time.perf_counter() - t0, 3)
    print(json.dumps(r), flush=True)
