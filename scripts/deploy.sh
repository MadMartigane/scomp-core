#!/usr/bin/env bash
# Builds the scomp-core release binary and deploys it to the production host.
# Runs on the production machine only.
#
# Usage: scripts/deploy.sh [--dry-run] [--bump patch|minor|major | --no-bump] [--no-restart]
# Default: bumps the patch version, commits, tags and pushes before building and restarting.
# Environment: SCOMP_DEPLOY_DEST overrides the destination directory (default: /opt/scomp-core).
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
cd "$ROOT"

readonly USAGE="usage: scripts/deploy.sh [--dry-run] [--bump patch|minor|major | --no-bump] [--no-restart]"
readonly REQUIRED_BRANCH="main"
readonly REMOTE="origin"
readonly SERVICE_NAME="scomp-core"
readonly DIST_BIN="target/dist/scomp-core"
readonly WORKSPACE_DIR="workspace"
readonly DEFAULT_DEST="/opt/scomp-core"
readonly WORKSPACE_MANIFEST="Cargo.toml"
readonly LOCK_FILE="Cargo.lock"
readonly PRIMARY_URL="https://scomp.baudchon.net"
readonly SECONDARY_URL="https://scomp.baudchon.me"
readonly PULL_REQUEST_URL="https://github.com/MadMartigane/scomp-core/compare/develop...main"

# Runtime directories created on the target by `just init`. They are
# excluded from the workspace sync so they survive --delete and are never
# overwritten from the source.
readonly RUNTIME_DIRS=(harnesses memory projects)

DEST="${SCOMP_DEPLOY_DEST:-$DEFAULT_DEST}"
dry_run=0
bump_level="patch"
bump_given=0
no_bump=0
no_restart=0
VERSION=""
COMMIT_SHA=""

die() {
  printf 'error: %s\n' "$1" >&2
  exit 1
}

# Prints the command in dry-run mode; otherwise runs it.
run() {
  if (( dry_run )); then
    printf '[dry-run] %s\n' "$(printf '%q ' "$@")"
  else
    "$@"
  fi
}

print_usage() {
  cat <<EOF
$USAGE

Options:
  --dry-run                    Print the commands that would run without modifying anything
  --bump patch|minor|major     Bump the workspace version before deploying (default: patch)
  --no-bump                    Skip bumping, committing, and tagging; push pending local main/tag
  --no-restart                 Skip 'sudo systemctl restart $SERVICE_NAME'
  -h, --help                   Show this help message and exit

Environment:
  SCOMP_DEPLOY_DEST            Override destination directory (default: $DEFAULT_DEST)
EOF
}

parse_options() {
  while (( $# > 0 )); do
    case "$1" in
      --dry-run)
        dry_run=1
        ;;
      --bump)
        if (( $# < 2 )) || [[ "$2" != patch && "$2" != minor && "$2" != major ]]; then
          die "--bump expects patch, minor or major. $USAGE"
        fi
        bump_level="$2"
        bump_given=1
        shift
        ;;
      --no-bump)
        no_bump=1
        ;;
      --no-restart)
        no_restart=1
        ;;
      -h|--help)
        print_usage
        exit 0
        ;;
      *)
        die "unknown option '$1'. $USAGE"
        ;;
    esac
    shift
  done

  if (( bump_given && no_bump )); then
    die "--bump and --no-bump cannot be combined"
  fi
}

check_branch() {
  local current_branch
  current_branch="$(git rev-parse --abbrev-ref HEAD)"
  if [[ "$current_branch" != "$REQUIRED_BRANCH" ]]; then
    die "production must be deployed from branch '$REQUIRED_BRANCH', but the current branch is '$current_branch'"
  fi
}

check_clean_tree() {
  if [[ -n "$(git status --porcelain)" ]]; then
    die "working tree is dirty; commit or stash your changes before deploying"
  fi
}

check_tools() {
  local tool
  for tool in git cargo just; do
    if ! command -v "$tool" >/dev/null 2>&1; then
      die "$tool not found in PATH; install it or add it to PATH before deploying"
    fi
  done
}

# Fetches the remote and refuses to release from a local branch that lacks remote commits.
check_origin() {
  if ! git fetch --tags "$REMOTE"; then
    die "git fetch $REMOTE failed; a production deploy needs network access to GitHub"
  fi
  local remote_commits_missing
  remote_commits_missing="$(git rev-list --count "HEAD..$REMOTE/$REQUIRED_BRANCH")"
  if (( remote_commits_missing > 0 )); then
    die "local $REQUIRED_BRANCH is behind $REMOTE/$REQUIRED_BRANCH or has diverged; run 'git pull --ff-only' and deploy again"
  fi
}

# Runs the repository gate (formatting, lints, UI guardrails, tests).
run_checks() {
  if ! run just check; then
    die "just check failed: fix the formatting, lint, UI or test errors above before deploying"
  fi
}

compute_next_version() {
  local current="$1"
  local level="$2"
  local major minor patch
  if [[ "$current" =~ ^([0-9]+)\.([0-9]+)\.([0-9]+)$ ]]; then
    major="${BASH_REMATCH[1]}"
    minor="${BASH_REMATCH[2]}"
    patch="${BASH_REMATCH[3]}"
    case "$level" in
      patch) printf '%s.%s.%s\n' "$major" "$minor" "$(( patch + 1 ))" ;;
      minor) printf '%s.%s.0\n' "$major" "$(( minor + 1 ))" ;;
      major) printf '%s.0.0\n' "$(( major + 1 ))" ;;
    esac
  else
    printf '<next>\n'
  fi
}

# Pushes an existing release (the branch and its local tag) without bumping, committing or tagging.
push_pending() {
  VERSION="$(cargo xtask version)"
  local tag="v$VERSION"
  local -a push_refs=("$REQUIRED_BRANCH")
  if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    push_refs+=("refs/tags/$tag")
  fi
  if ! run git push --atomic "$REMOTE" "${push_refs[@]}"; then
    die "push to $REMOTE failed; nothing was deployed"
  fi
}

# Bumps the workspace version, commits, tags and pushes the release before building.
release() {
  local current next tag

  if (( dry_run )); then
    current="$(cargo xtask version)"
    next="$(compute_next_version "$current" "$bump_level")"
    tag="v$next"
    run cargo xtask bump "$bump_level"
    run git add -- "$WORKSPACE_MANIFEST" "$LOCK_FILE"
    run git commit -m "chore: release $tag"
    run git tag --annotate "$tag" --message "Release $tag"
    run git push --atomic "$REMOTE" "$REQUIRED_BRANCH" "refs/tags/$tag"
    VERSION="$next"
    return
  fi

  # Until the release commit exists, any exit restores the manifest and lock file.
  trap 'git checkout HEAD -- "$WORKSPACE_MANIFEST" "$LOCK_FILE"' EXIT
  if ! cargo xtask bump "$bump_level"; then
    die "cargo xtask bump $bump_level failed; manifest and lock file were restored"
  fi

  next="$(cargo xtask version)" || die "cannot read bumped version via cargo xtask version"
  tag="v$next"
  if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
    die "tag $tag already exists locally or on $REMOTE; the version in $WORKSPACE_MANIFEST is behind the latest release"
  fi

  local changed_files expected_changes
  # git status --porcelain sorts paths, so the lock file comes first.
  expected_changes=" M $LOCK_FILE"$'\n'" M $WORKSPACE_MANIFEST"
  changed_files="$(git status --porcelain)"
  if [[ "$changed_files" != "$expected_changes" ]]; then
    die "the version bump must change only $WORKSPACE_MANIFEST and $LOCK_FILE; git status shows: $changed_files"
  fi

  git add -- "$WORKSPACE_MANIFEST" "$LOCK_FILE"
  if ! git commit -m "chore: release $tag"; then
    die "the release commit failed; the version bump was reverted"
  fi
  trap - EXIT

  git tag --annotate "$tag" --message "Release $tag"
  if ! git push --atomic "$REMOTE" "$REQUIRED_BRANCH" "refs/tags/$tag"; then
    die "push to $REMOTE failed; the release commit and tag $tag exist locally only. Fix access to $REMOTE, then run scripts/deploy.sh --no-bump"
  fi
  VERSION="$next"
}

verify_build() {
  if [[ ! -f "$DIST_BIN" || ! -x "$DIST_BIN" ]]; then
    die "build did not produce executable $DIST_BIN"
  fi
  if ! "$DIST_BIN" --version >/dev/null; then
    die "$DIST_BIN --version failed"
  fi
}

prepare_destination() {
  if (( dry_run )); then
    run mkdir -p "$DEST" "$DEST/data" "$DEST/$WORKSPACE_DIR"
    return
  fi
  if ! mkdir -p "$DEST" "$DEST/data" "$DEST/$WORKSPACE_DIR" || [[ ! -w "$DEST" ]]; then
    die "cannot write to $DEST. Run once: sudo mkdir -p $DEST && sudo chown \"\$USER\": $DEST"
  fi
}

# Installs the binary atomically via a sibling temp file to avoid ETXTBSY on a running daemon.
install_binary() {
  local target_bin="$DEST/scomp-core"
  local tmp_bin="$DEST/.scomp-core.tmp.$$"

  if (( dry_run )); then
    run cp -- "$DIST_BIN" "$tmp_bin"
    run chmod 0755 "$tmp_bin"
    run mv -f -- "$tmp_bin" "$target_bin"
    return
  fi

  if ! cp -- "$DIST_BIN" "$tmp_bin"; then
    rm -f -- "$tmp_bin"
    die "failed to copy $DIST_BIN to $tmp_bin"
  fi
  if ! chmod 0755 "$tmp_bin"; then
    rm -f -- "$tmp_bin"
    die "failed to set mode 0755 on $tmp_bin"
  fi
  if ! mv -f -- "$tmp_bin" "$target_bin"; then
    rm -f -- "$tmp_bin"
    die "failed to move $tmp_bin onto $target_bin"
  fi
}

# Syncs workspace/ into $DEST/workspace without touching scomp.toml or data/.
# Runtime directories (see RUNTIME_DIRS) are created on the target by
# `just init` and are excluded from the sync so they survive --delete.
sync_workspace() {
  if [[ ! -d "$WORKSPACE_DIR" ]]; then
    die "missing source directory '$WORKSPACE_DIR'"
  fi
  if command -v rsync >/dev/null 2>&1; then
    local -a exclude_args=()
    local dir
    for dir in "${RUNTIME_DIRS[@]}"; do
      exclude_args+=("--exclude=/$dir")
    done
    run rsync -a --delete "${exclude_args[@]}" "$WORKSPACE_DIR/" "$DEST/$WORKSPACE_DIR/"
  else
    sync_by_copy "$WORKSPACE_DIR" "$DEST/$WORKSPACE_DIR"
  fi
}

# Returns 0 if the given name is a runtime directory (see RUNTIME_DIRS).
is_runtime_dir() {
  local name="$1"
  local dir
  for dir in "${RUNTIME_DIRS[@]}"; do
    if [[ "$name" == "$dir" ]]; then
      return 0
    fi
  done
  return 1
}

# Copies a directory without rsync by staging inside the destination first.
# Top-level entries named harnesses, memory or projects are runtime directories
# created on the target by `just init`. Like the rsync --exclude flags in
# sync_workspace, they are never overwritten from the source and never pruned.
sync_by_copy() {
  local src_dir="$1"
  local dst_dir="$2"
  local stage_dir="$dst_dir/.deploy-stage-$$"
  local stage_name="${stage_dir##*/}"
  local quoted_stage enumerate_dir destination_path staged_path entry name

  if (( ! dry_run )); then
    printf -v quoted_stage '%q' "$stage_dir"
    trap "rm -rf -- $quoted_stage" EXIT
    trap 'exit 130' INT
    trap 'exit 143' TERM
  fi

  run rm -rf "$stage_dir"
  run mkdir -p "$stage_dir"
  # Copy top-level entries individually so runtime directories (and any secrets
  # inside them) are never staged.
  while IFS= read -r -d '' entry; do
    name="${entry##*/}"
    if is_runtime_dir "$name"; then
      continue
    fi
    if ! run cp -a -- "$entry" "$stage_dir/$name"; then
      run rm -rf "$stage_dir"
      die "failed to stage $entry into $stage_dir"
    fi
  done < <(find "$src_dir" -mindepth 1 -maxdepth 1 -print0)

  # Moves entries one by one. mv cannot replace a non-empty directory with a directory,
  # so conflicting directory targets are removed first. In dry-run mode nothing is staged,
  # so the source directory is enumerated instead.
  enumerate_dir=""
  if [[ -d "$stage_dir" ]]; then
    enumerate_dir="$stage_dir"
  elif (( dry_run )) && [[ -d "$src_dir" ]]; then
    enumerate_dir="$src_dir"
  fi

  if [[ -n "$enumerate_dir" ]]; then
    while IFS= read -r -d '' entry; do
      name="${entry##*/}"
      if is_runtime_dir "$name"; then
        continue
      fi
      destination_path="$dst_dir/$name"
      staged_path="$stage_dir/$name"
      if [[ -d "$destination_path" && ! -L "$destination_path" ]]; then
        run rm -rf -- "$destination_path"
      elif [[ -d "$entry" && ! -L "$entry" && ( -e "$destination_path" || -L "$destination_path" ) ]]; then
        run rm -rf -- "$destination_path"
      fi
      run mv -f -T -- "$staged_path" "$destination_path"
    done < <(find "$enumerate_dir" -mindepth 1 -maxdepth 1 -print0)
  fi

  # Prune stale entries from the destination, preserving runtime directories.
  if [[ -d "$dst_dir" && -d "$src_dir" ]]; then
    while IFS= read -r -d '' entry; do
      name="${entry##*/}"
      # Runtime directories are excluded from the sync (see sync_workspace).
      if is_runtime_dir "$name"; then
        continue
      fi
      if [[ ! -e "$src_dir/$name" && ! -L "$src_dir/$name" ]]; then
        run rm -rf -- "$entry"
      fi
    done < <(find "$dst_dir" -mindepth 1 -maxdepth 1 -not -name "$stage_name" -print0)
  fi

  run rmdir "$stage_dir"
  if (( ! dry_run )); then
    trap - EXIT INT TERM
  fi
}

restart_service() {
  if (( no_restart )); then
    return
  fi
  run sudo systemctl restart "$SERVICE_NAME"
}

report() {
  if (( dry_run )); then
    printf 'Dry run complete: would deploy v%s (commit %s) to %s\n' "$VERSION" "$COMMIT_SHA" "$DEST"
  else
    printf 'Deployed v%s (commit %s) to %s\n' "$VERSION" "$COMMIT_SHA" "$DEST"
  fi
  printf 'Public URLs: %s and %s\n' "$PRIMARY_URL" "$SECONDARY_URL"
  if [[ ! -f "$DEST/scomp.toml" ]]; then
    printf 'Note: %s/scomp.toml does not exist yet. Copy deploy/scomp.toml.example and configure admin.password_hash (see docs/deploy.md).\n' "$DEST"
  fi
  printf 'Reminder: update CHANGELOG.md if this release includes notable changes.\n'
  printf 'Open the pull request main -> develop: %s\n' "$PULL_REQUEST_URL"
}

main() {
  parse_options "$@"

  check_branch
  check_clean_tree
  check_tools
  check_origin
  run_checks

  if (( no_bump )); then
    push_pending
  else
    release
  fi
  COMMIT_SHA="$(git rev-parse --short HEAD)"

  run just dist
  if (( dry_run == 0 )); then
    verify_build
  fi

  prepare_destination
  install_binary
  sync_workspace
  restart_service
  report
}

main "$@"
