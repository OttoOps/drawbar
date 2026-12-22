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
case "$command ${1:-}" in
  "playwright test"|"playwright screenshot"|"playwright pdf"|"playwright codegen"|\
  "playwright open"|"playwright cr"|"playwright ff"|"playwright wk"|"playwright show-trace"|\
  "vitest "*|"vite build"|"tsc "*) ;;
  *) exec "$command" "$@" ;;
esac
for arg in "$@"; do
  case $arg in -h|--help|--list|--version|-V) exec "$command" "$@" ;; esac
done
export DRAWBAR_NPM_PATH=$PATH
IFS=: read -ra dirs <<<"$PATH"
lane_path=""
for dir in "${dirs[@]}"; do
  case $dir in */node_modules/.bin|*/node-gyp-bin) continue ;; /*) lane_path=${lane_path:+$lane_path:}$dir ;; esac
done
PATH=$lane_path exec -a browser-lane "$lane" --npm-command "$command" "$@"
