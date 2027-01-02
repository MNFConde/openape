#!/usr/bin/env bash
set -Eeuo pipefail

readonly ROOT="$(git -C "$(dirname -- "${BASH_SOURCE[0]}")" rev-parse --show-toplevel)"
readonly SOURCE="${GITHUB_WORKSPACE:-${ROOT}}"
readonly SHARD="${P10_MUTATION_SHARD:-0}"
readonly KEYS="${ROOT}/.mutation/shards/${SHARD}.json"
readonly WORKER="${ROOT}/.mutation/engine/worker.py"
readonly RESULTS="${RUNNER_TEMP:-/tmp}/results"
readonly CARGO_HOME_DIR="${RUNNER_TEMP:-/tmp}/p10-cargo-home"
readonly TARGET_DIR="${RUNNER_TEMP:-/tmp}/p10-cargo-target"
readonly TEST_HOME="${RUNNER_TEMP:-/tmp}/p10-runner-home"
readonly MIN_FREE_KIB="${P10_MUTATION_MIN_FREE_KIB:-8388608}"
readonly WORKER_TIMEOUT="${P10_MUTATION_TIMEOUT:-105m}"

die() {
  printf 'runner preparation error: %s\n' "$*" >&2
  exit 2
}

[[ "${SHARD}" =~ ^(0|[1-9][0-9]*)$ ]] || die "invalid shard id: ${SHARD}"
[[ -f "${WORKER}" ]] || die "missing worker: ${WORKER}"
[[ -f "${KEYS}" ]] || die "missing shard keys: ${KEYS}"
command -v python3 >/dev/null || die "python3 is required"
command -v sudo >/dev/null || die "sudo is required for Linux runner preparation"
[[ "$(id -un)" == runner ]] || die "expected the hosted runner account to be named runner"

mkdir -p -- "${RESULTS}" "${CARGO_HOME_DIR}" "${TARGET_DIR}" "${TEST_HOME}"
chmod 700 -- "${RESULTS}" "${CARGO_HOME_DIR}" "${TARGET_DIR}" "${TEST_HOME}"

available_kib="$(df -Pk "${TARGET_DIR}" | awk 'NR == 2 { print $4 }')"
[[ "${available_kib}" =~ ^[0-9]+$ ]] || die "could not read free space for ${TARGET_DIR}"
(( available_kib >= MIN_FREE_KIB )) || die "only ${available_kib} KiB free; need at least ${MIN_FREE_KIB} KiB"

python3 -c 'import json,sys; print(json.dumps({"runner":sys.argv[1],"shard":sys.argv[2],"keys":sys.argv[3],"free_kib":int(sys.argv[4])},sort_keys=True))' \
  "$(uname -a)" "${SHARD}" "${KEYS}" "${available_kib}" >"${RESULTS}/runner.json"

sudo apt-get update
sudo apt-get install -y --no-install-recommends \
  build-essential \
  libudev-dev \
  pkg-config \
  python3-venv \
  protobuf-compiler

# Rustup reads the pinned version and components from the fixed source tree.
export CARGO_HOME="${CARGO_HOME_DIR}"
export CARGO_TARGET_DIR="${TARGET_DIR}"
if ! command -v rustup >/dev/null; then
  die "rustup is missing from the hosted Ubuntu image"
fi
rustup toolchain install 1.100.1 --profile minimal
rustup show active-toolchain | tee "${RESULTS}/rust-toolchain.txt"
rustc --version | tee -a "${RESULTS}/rust-toolchain.txt"
cargo --version | tee -a "${RESULTS}/rust-toolchain.txt"
protoc --version | tee "${RESULTS}/protoc.txt"

# Resolve all locked Rust dependencies while network access is still available.
# Use an empty environment so the prefetch process cannot inherit Actions tokens.
env -i \
  PATH="${PATH}" \
  HOME="${TEST_HOME}" \
  CARGO_HOME="${CARGO_HOME_DIR}" \
  CARGO_TARGET_DIR="${TARGET_DIR}" \
  RUSTUP_HOME="${RUSTUP_HOME:-${HOME}/.rustup}" \
  CARGO_INCREMENTAL=0 \
  CARGO_PROFILE_DEV_DEBUG=0 \
  CARGO_PROFILE_TEST_DEBUG=0 \
  CARGO_NET_OFFLINE=false \
  CARGO_TERM_COLOR=never \
  cargo fetch --locked --target x86_64-unknown-linux-gnu

# Worker dependencies are intentionally not guessed here. Once worker.py
# declares its pinned Python dependencies, install them in this isolated venv.
python3 -m venv "${RUNNER_TEMP:-/tmp}/p10-python"
readonly PYTHON_BIN="${RUNNER_TEMP:-/tmp}/p10-python/bin"
"${PYTHON_BIN}/python3" --version | tee "${RESULTS}/python.txt"

"${PYTHON_BIN}/python3" -c 'import json,sys; p=sys.argv[1]; d=json.load(open(p)); d["worker_timeout"]=sys.argv[2]; json.dump(d,open(p,"w"),sort_keys=True)' \
  "${RESULTS}/runner.json" "${WORKER_TIMEOUT}"
export RUSTUP_HOME="${RUSTUP_HOME:-${HOME}/.rustup}"
set +e
sudo env -i \
  PATH="${PYTHON_BIN}:${PATH}" \
  HOME="${TEST_HOME}" \
  RUNNER_TEMP="${RUNNER_TEMP:-/tmp}" \
  CARGO_HOME="${CARGO_HOME_DIR}" \
  CARGO_TARGET_DIR="${TARGET_DIR}" \
  RUSTUP_HOME="${RUSTUP_HOME}" \
  CARGO_INCREMENTAL=0 \
  CARGO_PROFILE_DEV_DEBUG=0 \
  CARGO_PROFILE_TEST_DEBUG=0 \
  CARGO_NET_OFFLINE=true \
  CARGO_TERM_COLOR=never \
  timeout --signal=TERM --kill-after=60s "${WORKER_TIMEOUT}" \
    unshare --pid --fork --mount-proc --net \
    bash -ec 'ip link set lo up; exec "$@"' -- runuser -u runner -- env -i \
      PATH="${PYTHON_BIN}:${PATH}" \
      HOME="${TEST_HOME}" \
      RUNNER_TEMP="${RUNNER_TEMP:-/tmp}" \
      CARGO_HOME="${CARGO_HOME_DIR}" \
      CARGO_TARGET_DIR="${TARGET_DIR}" \
      RUSTUP_HOME="${RUSTUP_HOME}" \
      CARGO_INCREMENTAL=0 \
      CARGO_PROFILE_DEV_DEBUG=0 \
      CARGO_PROFILE_TEST_DEBUG=0 \
      CARGO_NET_OFFLINE=true \
      CARGO_TERM_COLOR=never \
      python3 "${WORKER}" \
        --source "${SOURCE}" \
        --baseline "${ROOT}/.mutation/baseline.json" --keys "${KEYS}" \
        --output "${RESULTS}"
worker_status=$?
set -e
printf '%s\n' "${worker_status}" >"${RESULTS}/worker-exit-code.txt"
exit "${worker_status}"
