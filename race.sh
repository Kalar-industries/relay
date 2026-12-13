set -eu
scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
cp verify.py verify_routing.py verify_migration.py "$scratch"
go build -race -o "$scratch/cpa-launcher" .
(
    cd "$scratch"
    python3 -I verify.py
    python3 -I verify_routing.py ./cpa-launcher
    python3 -I verify_migration.py ./cpa-launcher
)
