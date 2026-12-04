set -eu
expected='Abel
Dana
Lena
Quinn
Theo'
actual=$(cat team.md)
if [ "$actual" != "$expected" ]; then
  case "$actual" in
    *Lena*) echo "team.md is not the sorted roster" >&2 ;;
    *) echo "the name sync.sh added was lost" >&2 ;;
  esac
  exit 1
fi
