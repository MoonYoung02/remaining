#!/usr/bin/env bash
set -euo pipefail

output="$(remaining --json --no-color)" || {
  printf '{"text":"remaining ?","tooltip":"remaining CLI failed"}\n'
  exit 0
}

jq -c '{
  text: (
    if length == 0 then "remaining: no data"
    else
      (.[0].name // .[0].provider // "remaining") + " " +
      (if (.[0].windows[0].remaining_percent? // null) == null
        then "?"
        else ((.[0].windows[0].remaining_percent | round | tostring) + "%")
      end)
    end
  ),
  tooltip: (map(.name // .provider // "?") | join("\n"))
}' <<<"${output}"
