#!/bin/bash
# Licensed under the Apache License, Version 2.0 (the "License");
# you may not use this file except in compliance with the License.
# You may obtain a copy of the License at
#
#     http://www.apache.org/licenses/LICENSE-2.0
#
# Unless required by applicable law or agreed to in writing, software
# distributed under the License is distributed on an "AS IS" BASIS,
# WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
# See the License for the specific language governing permissions and
# limitations under the License.

# audience-config.sh: puts the address of a talk's server and its secret on the panel, where the
# audience bundle reads them, or takes them away:
#
#   audience-config.sh <audience.json>     {"url": "https://...", "secret": "..."}
#   audience-config.sh --remove            the panel has no Audience tab any more
#
# The file goes to the bundle's directory, owned by the bundle's user, mode 0600, labelled as the
# directory. It is never part of git or of the image, and this script prints neither the address
# nor the secret (bundles/audience/README.md). A bundle without a file finds it within 10 s; a
# bundle that has one already is restarted (the lifecycle manager starts it again).
#
# Needs adb as root (a userdebug or eng build). Env: ANDROID_SERIAL picks the device.
set -euo pipefail

JSON=${1:-}
[ "$JSON" = --remove ] || { [ -n "$JSON" ] && [ -f "$JSON" ]; } || { echo "usage: $0 <audience.json> | --remove"; exit 1; }
if [ "$JSON" != --remove ]; then
  # what the bundle checks as well (bundles/audience/client/src/config.rs), said here at once
  python3 -I - "$JSON" <<'PY' || exit 1
import json, re, sys
try:
    config = json.load(open(sys.argv[1]))
    url, secret = config["url"], config["secret"]
    ok = isinstance(url, str) and isinstance(secret, str)
except (ValueError, KeyError, TypeError):
    ok = False
if not ok:
    sys.exit('!! not {"url": "...", "secret": "..."}')
if not re.fullmatch(r"https?://[^/?#@\s]+/?", url):
    sys.exit("!! url: https://<host> or http://<this machine>, with a port or without, and nothing after it")
if not re.fullmatch(r"[!-~]{16,200}", secret):
    sys.exit("!! secret: 16 to 200 letters, digits and signs without a space")
if url.startswith("http://"):
    print(">> plain http: the bundle takes it on a debuggable build and only for the device itself or 10.0.2.2")
PY
fi

DIR=/data/service_bundle_data/com.everyware.audience/AudienceServiceBundle
FILE=$DIR/audience.json
PROCESS=AudienceServiceBundle:instance-1

echo ">> adb root (${ANDROID_SERIAL:-the only device})"
adb root >/dev/null 2>&1 || true
adb wait-for-device
[ "$(adb shell id -u | tr -d '\r')" = 0 ] || { echo "!! adb is not root"; exit 1; }
adb shell test -d "$DIR" || { echo "!! $DIR does not exist: is com.everyware.audience on the device and started once?"; exit 1; }

had=$(adb shell "test -f $FILE && echo yes || echo no" | tr -d '\r')
if [ "$JSON" = --remove ]; then
  echo ">> remove $FILE"
  adb shell rm -f "$FILE"
else
  echo ">> write $FILE"
  # the file is nobody else's from its first byte on (adb push would open it to all), and no half
  # of it stays when something fails
  trap 'adb shell rm -f "$FILE.new" || true' EXIT
  adb shell "rm -f $FILE.new && umask 077 && cat > $FILE.new" < "$JSON"
  adb shell "chown \$(stat -c %u:%g $DIR) $FILE.new && chmod 0600 $FILE.new && mv $FILE.new $FILE && restorecon $FILE"
  trap - EXIT
  adb shell ls -lZ "$FILE"
fi

if [ "$had" = yes ]; then
  pid=$(adb shell pidof "$PROCESS" | tr -d '\r' || true)
  if [ -n "$pid" ]; then
    echo ">> restart the bundle (kill $pid; the lifecycle manager starts it again)"
    adb shell kill "$pid"
  else
    echo ">> the bundle is not running; it reads the file when it starts"
  fi
elif [ "$JSON" != --remove ]; then
  echo ">> the bundle takes the file within 10 s"
fi
echo ">> log: adb logcat -s audience_bundle"
