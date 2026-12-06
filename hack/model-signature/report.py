"""H1-H6 of hack/model-signature/README.md, as written there, from the JSON
lines run.sh wrote. Usage: report.py results.jsonl"""
import json
import statistics
import sys

rows = [json.loads(l) for l in open(sys.argv[1]) if l.strip()]
reps = [r for r in rows if "arm" in r]
cases = {r["case"]: r for r in rows if "case" in r}
S = [r for r in reps if r["arm"] == "S"]
U = [r for r in reps if r["arm"] == "U"]
out = []
p = out.append

p("| rep | arm | ready_s | fetch_s | verify_s | HTTP | restarts |")
p("|---|---|---|---|---|---|---|")
for r in reps:
    p(f"| {r['rep']} | {r['arm']} | {r['ready_s']} | {r['fetch_s']} | {r['verify_s']} | {r['http']} | {r['restarts']} |")
p("")
p("| case | expected | model-verify exit | inference started | last log line |")
p("|---|---|---|---|---|")
for name, r in cases.items():
    if name == "n8-control":
        continue
    last = (r.get("log") or "").strip().splitlines()[-1:] or [""]
    p(f"| {name} | {r['expect']} | {r['verify_exit']} | {r['inference_started']} | {last[0][:160]} |")
ctl = cases.get("n8-control", {}).get("policy", "missing")
p(f"\nN8 control (policy blocks Sigstore): {ctl}")
p("")

h1 = len(S) == 3 and all(r["http"] == 200 and r["restarts"] == 0 for r in S)
p(f"- H1 (a signed model serves, 3/3 Ready + 200 + 0 restarts): {'HOLDS' if h1 else 'REFUTED'} ({len(S)} S reps)")

refusal = ["n1-unsigned", "n2-weights", "n3-config", "n4-added", "n5-removed", "n6-signer"]
if ctl == "enforced":
    refusal.append("n8-offline")
refused = [c for c in refusal if c in cases and cases[c]["verify_exit"] not in (None, 0) and not cases[c]["inference_started"]]
missing = [c for c in refusal if c not in refused]
h2 = not missing
p(f"- H2 (refusal before load, {len(refusal)} counted cases): {'HOLDS' if h2 else 'REFUTED'}: refused {len(refused)}/{len(refusal)}"
  + (f", not refused: {', '.join(missing)}" if missing else "")
  + ("" if ctl == "enforced" else "; N8 NOT MEASURED (policy not enforced)"))

vs = [r["verify_s"] for r in S if r["verify_s"] is not None]
h3 = len(vs) == len(S) and len(S) > 0 and max(vs) <= 30
p(f"- H3 (verify_s <= 30 s every S rep): {'HOLDS' if h3 else 'REFUTED'}: verify_s {vs}, fetch_s {[r['fetch_s'] for r in S]}")

if S and U:
    d = statistics.median(r["ready_s"] for r in S) - statistics.median(r["ready_s"] for r in U)
    p(f"- H4 (median ready_s S - U <= 60 s): {'HOLDS' if d <= 60 else 'REFUTED'}: {d:+.0f} s "
      f"(S {sorted(r['ready_s'] for r in S)}, U {sorted(r['ready_s'] for r in U)})")
else:
    p("- H4: NOT MEASURED (an arm has no rep)")

n7 = cases.get("n7-replay", {})
p(f"- H5 (replay of a signed set under another prefix is admitted): {'HOLDS' if n7.get('verify_exit') == 0 else 'REFUTED'} (exit {n7.get('verify_exit')})")
p("- H6 (no roll without the field): unit test `without_a_signature_the_pod_is_unchanged` (job check)")
print("\n".join(out))
