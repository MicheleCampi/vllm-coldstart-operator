"""Per-rep metrics and the verdicts of H1-H4 (README), from the JSON lines
of run.sh. Usage: report.py results.jsonl [more.jsonl ...]
Prints a Markdown table and one line per hypothesis; the rules are the
README's, applied as written."""
import json
import statistics as st
import sys

reps = [json.loads(l) for f in sys.argv[1:] for l in open(f) if l.strip()]
rows = []
for r in reps:
    q = r["requests"]
    first = q[0]["ttft"]
    rest = [x["ttft"] for x in q[1:] if x["ttft"] is not None]
    steady = st.median(rest) if rest else None
    ratio = round(first / steady, 2) if first and steady else None
    rows.append(dict(job=r["job"], rep=r["rep"], arm=r["arm"], ready_s=r["ready_s"],
                     restarts=r["restarts"], first=first, steady=steady, ratio=ratio,
                     prompt_tokens=q[0].get("prompt_tokens"),
                     bad=sum(1 for x in q if x["code"] != 200 or x["ttft"] is None)))
print("| job | rep | arm | ready s | first TTFT s | steady TTFT s | ratio | prompt tokens | non-200 | restarts |")
print("|---|---|---|---|---|---|---|---|---|---|")
for x in rows:
    print(f"| {x['job']} | {x['rep']} | {x['arm']} | {x['ready_s']} | {x['first']} | {x['steady']} | {x['ratio']} | {x['prompt_tokens']} | {x['bad']} | {x['restarts']} |")
A = [x for x in rows if x["arm"] == "A"]
B = [x for x in rows if x["arm"] == "B"]
h1 = sum(1 for x in A if x["ratio"] is not None and x["ratio"] >= 2.0)
h2 = sum(1 for x in B if x["ratio"] is not None and x["ratio"] <= 1.5)
print()
def verdict(ok, n):
    # Amendment 1: the rule applies to a complete run (6 reps per arm).
    return "incomplete (rule needs 6 reps)" if n < 6 else ("holds" if ok >= 5 else "refuted")


print(f"H1 ratio >= 2.0 in arm A: {h1}/{len(A)} -> {verdict(h1, len(A))} (rule: >= 5 of 6)")
print(f"H2 ratio <= 1.5 in arm B: {h2}/{len(B)} -> {verdict(h2, len(B))} (rule: >= 5 of 6)")
h3 = True
for job in sorted({x["job"] for x in rows}):
    a = st.median([x["ready_s"] for x in A if x["job"] == job])
    b = st.median([x["ready_s"] for x in B if x["job"] == job])
    h3 &= (b - a) <= 60
    print(f"H3 job {job}: median ready_s B {b} - A {a} = {b - a} s (rule: <= 60)")
print(f"H3 -> {'holds' if h3 else 'refuted'}")
bad = sum(x["bad"] for x in rows)
rs = sum(x["restarts"] for x in rows)
n = sum(len(r["requests"]) for r in reps)
print(f"H4 non-200 or no token {bad}/{n}, restarts {rs} -> {'holds' if bad == 0 and rs == 0 else 'refuted'} (plus unit test the_default_warmup_is_unchanged)")
