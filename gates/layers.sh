#!/usr/bin/env bash
# Which crate may depend on which (`docs/architecture-target.md` §2, §9).
#
# The five parts have one rule each, and the rules are about *direction*:
#
#   Agent 机制 (kernel, plexus, harness)  no atomcode dependency at all
#   Agent 能力行 (capabilities, review)    may depend on the mechanism
#   Product (coding, today)                mechanism + rows; knows no front end
#   Host (cli, daemon, runtime-host)       may depend on everything
#   UI (tui)                               the mechanism's seams and protocols;
#                                          knows neither Host nor Product
#
# Written because the directions are invisible at the call site: adding
# `atomcode-host-api` to `atomcode-coding` compiled, ran, and passed every test —
# it was wrong only against a rule nothing enforced. It is checked here rather
# than by reading, because a rule nobody can run is a rule that drifts.
#
# Deliberately NOT a `cargo metadata` graph walk: the direct edges in each
# Cargo.toml are the thing being judged. A transitive edge is not a violation —
# `cli` pulling `kernel` through `coding` is fine.
set -uo pipefail
cd "$(dirname "$0")/.."

fail=0
say() { printf '\033[2m→\033[0m %s\n' "$1"; }
ok() { printf '\033[32m  ok\033[0m   %s\n' "$1"; }
bad() {
  printf '\033[31m  FAIL\033[0m %s\n' "$1"
  printf '         %s\n' "$2"
  fail=1
}

# The direct atomcode dependencies of a crate, one per line.
deps() {
  local manifest="crates/$1/Cargo.toml"
  [ -f "$manifest" ] || { echo "__no_such_crate__"; return; }
  # Dependency tables only: `[features]` names crates too (`atomgit =
  # ["atomcode-capabilities/atomgit"]`), and a feature is not an edge.
  awk '
    /^\[(dependencies|dev-dependencies|build-dependencies|target\..*dependencies)\]/ { on = 1; next }
    /^\[/ { on = 0 }
    on && /^atomcode-[a-z-]+ *=/ { sub(/ *=.*/, ""); print }
  ' "$manifest" | sort -u
}

# `$1` must not depend on any of `$2...`.
forbid() {
  local who="$1"; shift
  local found=""
  local have
  have="$(deps "$who")"
  for banned in "$@"; do
    if printf '%s\n' "$have" | grep -qx "$banned"; then
      found="$found $banned"
    fi
  done
  [ -z "$found" ] && return 0
  echo "$found"
  return 1
}

say "Agent 机制:零 atomcode 内部依赖"
mechanism_bad=0
for crate in atomcode-kernel atomcode-plexus; do
  have="$(deps "$crate" | grep -v '^__' || true)"
  if [ -n "$have" ]; then
    bad "Agent 机制:零 atomcode 内部依赖" \
      "$crate 依赖了:$(echo $have) —— 机制不许依赖任何 atomcode crate(§2.1)"
    mechanism_bad=1
  fi
done
[ "$mechanism_bad" = 0 ] && ok "Agent 机制:零 atomcode 内部依赖"

# `harness` is the third crate of the mechanism and today it breaks the same
# rule: 18 files reach into `atomcode-capabilities` (§9 lists it among the known
# mixed layers, "harness 含 UI 行与 launch"). Recorded as a debt with a number
# rather than asserted, so it can only shrink — the same shape as the criterion
# ratchet.
#
# What the number counts is every direct atomcode edge, `plexus` and `kernel`
# included — they are the mechanism itself, so the floor is 2 rather than 0.
# 2026-09-18: 6 → 5, `host.rs` moved out to `atomcode-tree-host` because a host
# answering the front-end contracts is not the mechanism's job.
# 2026-12-01: 5 → 4, the baseline caught up with c5348a3c2 (the two review rows
# moved to coding, so `atomcode-review` left harness).
say "harness 欠的混层债只能变小"
harness_debt="$(deps atomcode-harness | grep -v '^__' | wc -l | tr -d ' ')"
harness_budget="$(cat gates/harness-layer.baseline 2>/dev/null || echo 99)"
if [ "$harness_debt" -gt "$harness_budget" ]; then
  bad "harness 欠的混层债只能变小" \
    "harness 现在有 $harness_debt 条 atomcode 依赖,基线是 $harness_budget —— 机制层该是 0(§2.1)"
else
  ok "harness 欠的混层债只能变小($harness_debt ≤ $harness_budget)"
fi

# The message tables. Both the product's config crate and the screen depend on
# them, which is only sound while they depend on nothing: a leaf that grew an
# `atomcode-*` edge would drag that crate into `atomcode-tui` behind everyone's
# back, and the UI rule below would still pass because the edge is transitive.
say "词表是叶子:零 atomcode 依赖"
have="$(deps atomcode-i18n | grep -v '^__' || true)"
if [ -z "$have" ]; then
  ok "词表是叶子:零 atomcode 依赖"
else
  bad "词表是叶子:零 atomcode 依赖" \
    "atomcode-i18n 依赖了:$(echo $have) —— 屏幕与产品都读它,它必须什么都不读"
fi

say "UI 不认 Host,也不认 Product"
if out="$(forbid atomcode-tui atomcode-coding atomcode atomcode-runtime-host)"; then
  ok "UI 不认 Host,也不认 Product"
else
  bad "UI 不认 Host,也不认 Product" \
    "tui 依赖了:$out —— 屏幕不该认识宿主或产品(§2.5)"
fi

say "Product 不认前端,也不认宿主"
if out="$(forbid atomcode-coding atomcode-host-api atomcode-tui atomcode atomcode-runtime-host)"; then
  ok "Product 不认前端,也不认宿主"
else
  bad "Product 不认前端,也不认宿主" \
    "coding 依赖了:$out —— 前端契约与宿主装配都在它上面(§2.3)"
fi

# `atomcode-runtime-host` is the host's wiring: hosts embed it, nothing else may
# reach up to it. And it must not reach sideways into the hosts that embed it —
# the daemon embeds it (an edge back is a cycle), and a screen is not a layer
# it may use.
say "宿主装配只给宿主用"
users=""
for manifest in crates/*/Cargo.toml; do
  crate="$(basename "$(dirname "$manifest")")"
  case "$crate" in
    atomcode-cli | atomcode-daemon | atomcode-runtime-host) continue ;;
  esac
  if forbid "$crate" atomcode-runtime-host >/dev/null; then :; else
    users="$users $crate"
  fi
done
if [ -z "$users" ]; then
  ok "宿主装配只给宿主用"
else
  bad "宿主装配只给宿主用" \
    "依赖了 atomcode-runtime-host:$users —— 只有宿主(cli、daemon)能嵌它(§2.4)"
fi

say "宿主装配不认 daemon,也不认屏幕"
if out="$(forbid atomcode-runtime-host atomcode-daemon atomcode-tui atomcode)"; then
  ok "宿主装配不认 daemon,也不认屏幕"
else
  bad "宿主装配不认 daemon,也不认屏幕" \
    "runtime-host 依赖了:$out —— 嵌它的宿主在它上面,屏幕不是它能伸手的层"
fi

say "契约零实现:host-api 只依赖 kernel"
have="$(deps atomcode-host-api | grep -v '^__' || true)"
if [ "$have" = "atomcode-kernel" ]; then
  ok "契约零实现:host-api 只依赖 kernel"
else
  bad "契约零实现:host-api 只依赖 kernel" \
    "host-api 依赖了:$(echo $have) —— 契约一旦依赖它的某个实现,就不再是契约"
fi

if [ "$fail" = 0 ]; then
  printf '\033[32m\n分层闸门: 通过\033[0m\n'
else
  printf '\033[31m\n分层闸门: 失败\033[0m\n'
fi
exit "$fail"
