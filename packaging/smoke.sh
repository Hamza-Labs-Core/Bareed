set -eu
profile=$(mktemp -d)
target/release/bareed-desktop --data-dir "$profile" &
pid=$!
trap 'kill "$pid" 2>/dev/null || true' EXIT
for i in {1..60}; do
  kill -0 "$pid"
  if test -s "$profile/mail.rocks/CURRENT"; then
    sleep 2
    kill -0 "$pid"
    exit 0
  fi
  sleep 1
done
exit 1
