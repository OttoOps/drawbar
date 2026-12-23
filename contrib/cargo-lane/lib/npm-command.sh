#!/bin/bash
set -u
here=${0%/*}
command=${0##*/}
lane=$DRAWBAR_NPM_LANE
unset DRAWBAR_NPM_LANE
while [[ :$PATH: == *":$here:"* ]]; do
  PATH=:$PATH:
  PATH=${PATH//":$here:"/:}
  PATH=${PATH#:}
  PATH=${PATH%:}
done
vite_build() {
  while [ "$#" -gt 0 ]; do
    case $1 in
      build) return 0 ;;
      --|preview|serve|dev) return 1 ;;
      -c|--config|-m|--mode|-l|--logLevel|--base|--configLoader) shift ;;
    esac
    shift
  done
  return 1
}

case "$command ${1:-}" in
  "playwright test"|"playwright screenshot"|"playwright pdf"|"playwright codegen"|\
  "playwright open"|"playwright cr"|"playwright ff"|"playwright wk"|"playwright show-trace"|\
  "vitest "*|"tsc "*) ;;
  "vite "*) vite_build "$@" || exec "$command" "$@" ;;
  *) exec "$command" "$@" ;;
esac
for arg in "$@"; do
  case $arg in
    --) break ;;
    -h|--help|--version) exec "$command" "$@" ;;
    --list|-V) [ "$command" != playwright ] || exec "$command" "$@" ;;
  esac
done
export DRAWBAR_NPM_PATH=$PATH
IFS=: read -ra dirs <<<"$PATH"
lane_path=""
for dir in "${dirs[@]}"; do
  case $dir in */node_modules/.bin|*/node-gyp-bin) continue ;; /*) lane_path=${lane_path:+$lane_path:}$dir ;; esac
done
PATH=$lane_path exec -a browser-lane "$lane" --npm-command "$command" "$@"
