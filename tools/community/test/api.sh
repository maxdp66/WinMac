#!/bin/bash
# End-to-end check of the community API against a running server with the seeds loaded and
# ADMIN_KEY=test-admin, IP_SALT=test-salt, BLOCKED_TERMS=foo,bar in .dev.vars: npx wrangler dev --port 8799, then test/api.sh
B=${1:-http://127.0.0.1:8799}
A=11111111-1111-4111-8111-111111111111; C=22222222-2222-4222-8222-222222222222
j() { python3 -c "import sys,json; d=json.load(sys.stdin); print($1)"; }
ok() { if [ "$1" = "$2" ]; then echo "ok   $3"; else echo "FAIL $3: got '$1' want '$2'"; failed=1; fi; }
failed=0

ok "$(curl -s "$B/v1/configs?sort=preferred" | j 'len(d["configs"])')" 4 "4 seeds listed"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M5%20Pro&family=10&ram=24" | j 'd["configs"][0]["id"]')" c_m5prorays1 "match puts M5 Pro first on an M5 Pro"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M1%20Max&family=7&ram=32" | j 'd["configs"][0]["id"]')" c_m1max32bal "match puts M1 Max first on an M1 Max"
ok "$(curl -s "$B/v1/configs?sort=match&chip=M2&family=8&ram=16" | j 'd["configs"][0]["hardware"]["ramGB"]')" 16 "any-Mac 16 GB sets first on an M2 16 GB"
ok "$(curl -s "$B/v1/configs" | j 'sorted({c["title"] for c in d["configs"]})[0]')" "1080p, 55%, no rays" "titles come from the switches"
ok "$(curl -s "$B/v1/configs?onlyRam=1&ram=16" | j 'len(d["configs"])')" 2 "16 GB filter"

up=$(curl -s -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' \
  -d '{"name":"Air 720p","author":"tester","note":"cool and quiet","fps":31,"hardware":{"chip":"Apple M3","ramGB":16,"macos":"26.2"},"switches":{"WINMAC_OUTPUT":"1280x720","RAYS":"0","WINMAC_GAME_DIR":"Z:\\x"}}')
id=$(echo "$up" | j 'd["id"]')
ok "$(echo "$up" | j 'd["hardware"]["family"], d["dropped"], d["mine"]')" "9 ['WINMAC_GAME_DIR'] True" "upload normalized, game folder dropped"
ok "$(echo "$up" | j 'd["line"]')" "RAYS='0' WINMAC_OUTPUT='1280x720'" "switch line"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"Air 720p","hardware":{},"switches":{"WINMAC_OUTPUT":"1280x720","RAYS":"0"}}')" 409 "same switches twice refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"like foo","switches":{"RAYS":"0"}}')" 422 "blocked word refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H 'content-type: application/json' -d '{"name":"anon","switches":{"RAYS":"0"}}')" 400 "upload without install id refused"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/configs" -H "x-winmac-install: $A" -H 'content-type: application/json' -d '{"name":"evil","switches":{"RAYS":"$(id)"}}')" 422 "shell value refused"

ok "$(curl -s -o /dev/null -w '%{http_code}' -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $A")" 403 "uploader cannot prefer their own"
ok "$(curl -s -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 1 "prefer counts"
ok "$(curl -s -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 1 "prefer again by the same install does not count twice"
ok "$(curl -s "$B/v1/configs/$id" -H "x-winmac-install: $C" | j 'd["preferred"], d["mine"]')" "True False" "preferred flag for the preferring install"
ok "$(curl -s "$B/v1/configs?sort=preferred" | j 'd["configs"][0]["id"]')" "$id" "most preferred first"
ok "$(curl -s -X DELETE "$B/v1/configs/$id/prefer" -H "x-winmac-install: $C" | j 'd["prefers"]')" 0 "prefer taken back"
# Eight installs of one network at once: no more than three count.
for n in 1 2 3 4 5 6 7 8; do
  curl -s -o /dev/null -w '%{http_code}\n' -X PUT "$B/v1/configs/$id/prefer" -H "x-winmac-install: $n$n$n$n$n$n$n$n-3333-4333-8333-333333333333" &
done | sort | uniq -c | tr -s ' \n' ' ' > "${TMPDIR:-/tmp}/prefers.$$"
ok "$(cat "${TMPDIR:-/tmp}/prefers.$$")" " 3 200 5 429 " "three prefers a network, also at once"; rm -f "${TMPDIR:-/tmp}/prefers.$$"
ok "$(curl -s "$B/v1/configs?sort=new" | j 'd["configs"][0]["id"]')" "$id" "newest first"
ok "$(curl -s "$B/v1/configs?mine=1" -H "x-winmac-install: $A" | j 'len(d["configs"])')" 1 "mine lists only own"

# Fields the app sends from step 3 of the redesign on. The upload above has none of them, as from an older app.
ok "$(echo "$up" | j 'd["hardware"]["model"], d["hardware"]["fanless"], d["hardware"]["gpuCores"], d["appVersion"], d["fpsSource"]')" "None None None None typed" "an older app's upload has no new fields"
air=$(curl -s -X POST "$B/v1/configs" -H "x-winmac-install: $C" -H 'content-type: application/json' \
  -d '{"name":"Air","fps":44,"appVersion":"0.1.17","hardware":{"chip":"M5","ramGB":16,"macos":"27.2","model":"MacBook Air","gpuCores":10},"switches":{"RAYS":"1"}}')
airid=$(echo "$air" | j 'd["id"]')
ok "$(echo "$air" | j 'd["hardware"]["model"], d["hardware"]["fanless"], d["hardware"]["gpuCores"], d["appVersion"]')" "MacBook Air True 10 0.1.17" "the Mac is described"
ok "$(curl -s "$B/v1/configs?sort=fps" | j '[c["fps"] for c in d["configs"]]')" "[44, 31, None, None, None, None]" "highest frame rate first, none last"
ok "$(curl -s "$B/v1/configs?sort=old" | j 'd["configs"][0]["id"]')" c_16gb720fps "oldest first"
curl -s -o /dev/null -X DELETE "$B/v1/configs/$airid" -H "x-winmac-install: $C"

ok "$(curl -s -o /dev/null -w '%{http_code}' -X DELETE "$B/v1/configs/$id" -H "x-winmac-install: $C")" 404 "others cannot delete"
ok "$(curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/admin/configs/$id" -d '{"hidden":true}')" 401 "admin needs key"
ok "$(curl -s -X POST "$B/v1/admin/configs/$id" -H 'authorization: Bearer test-admin' -d '{"hidden":true}' | j 'd["hidden"]')" True "admin hides"
ok "$(curl -s -o /dev/null -w '%{http_code}' "$B/v1/configs/$id")" 404 "hidden config gone"
curl -s -o /dev/null -X POST "$B/v1/admin/configs/$id" -H 'authorization: Bearer test-admin' -d '{"hidden":false}'
ok "$(curl -s -X POST "$B/v1/configs/$id/report" -H "x-winmac-install: $C" -d '{"reason":"broken"}' | j 'd["reported"]')" True "report accepted"
ok "$(curl -s "$B/v1/admin/reported" -H 'authorization: Bearer test-admin' | j 'd["configs"][0]["reasons"]')" broken "admin sees report reasons"
ok "$(curl -s -X DELETE "$B/v1/configs/$id" -H "x-winmac-install: $A" | j 'd["deleted"]')" "$id" "owner deletes"
res=$(curl -s -X POST "$B/v1/configs" -H "x-winmac-install: $C" -H 'content-type: application/json' \
  -d '{"name":"Measured","fps":99,"hardware":{"chip":"M5 Pro","ramGB":24},"switches":{"RAYS":"1","WINMAC_HDR":"1"},"result":{"scene":"test-scene","sceneVersion":1,"fps":27.23,"low":25.1,"p99":50.9,"gpuMs":36.5,"hitches":2,"seconds":60}}')
ok "$(echo "$res" | j 'd["fps"], d["fpsSource"], d["result"]["scene"], d["result"]["low"]')" "27.2 measured test-scene 25.1" "a result decides the frame rate"
curl -s -o /dev/null -X DELETE "$B/v1/configs/$(echo "$res" | j 'd["id"]')" -H "x-winmac-install: $C"

# Scenes: made up here, so the test needs no scene of ours. send <version> <name> [admin key]
send() {
  python3 - "$1" "$2" <<'PY' | curl -s -o /dev/null -w '%{http_code}' -X POST "$B/v1/admin/scenes" -H "authorization: Bearer ${3:-test-admin}" -d @-
import json, sys
file = json.dumps({"format": 1, "id": "test-scene", "version": int(sys.argv[1]), "name": sys.argv[2], "seconds": 60,
                   "clock": "15:00", "weather": "clear"}, indent=1)
print(json.dumps({"scene": file, "signature": "-----BEGIN SSH SIGNATURE-----\nU1NI\n-----END SSH SIGNATURE-----\n"}))
PY
}
ok "$(send 1 One wrong)" 401 "a scene needs the admin key"
ok "$(send 1 One)" 201 "admin adds a scene"
ok "$(send 1 Other)" 409 "a version cannot become another file"
ok "$(send 1 One)" 201 "the same file again is fine"
ok "$(send 2 Two)" 201 "a newer version"
ok "$(curl -s "$B/v1/scenes" | j '[(s["version"], s["name"], s["bytes"] > 50) for s in d["scenes"] if s["id"] == "test-scene"]')" "[(2, 'Two', True)]" "only the newest version is listed"
ok "$(curl -s "$B/v1/scenes/test-scene" | j 'd["version"], json.loads(d["scene"])["name"], d["signature"][:14]')" "2 Two -----BEGIN SSH" "a scene comes with its file and signature"
ok "$(curl -s -X DELETE "$B/v1/admin/scenes/test-scene" -H 'authorization: Bearer test-admin' | j 'd["hidden"]')" test-scene "admin hides a scene"
ok "$(curl -s -o /dev/null -w '%{http_code}' "$B/v1/scenes/test-scene")" 404 "a hidden scene is gone"
ok "$(curl -s -o /dev/null -w '%{http_code}' "$B/")" 200 "browse page served"
exit "$failed"
