#!/usr/bin/env bash
set -euo pipefail

: "${HOME:?HOME is not set}"

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
UUID="remaining@jsut21.github.io"
LEGACY_UUID="remainingbar@local"
SCHEMA_ID="org.gnome.shell.extensions.remaining"
PREVIOUS_SCHEMA_ID="io.github.jsut21.remaining"
LEGACY_SCHEMA_ID="org.gnome.shell.extensions.remainingbar"
SOURCE="${SCRIPT_DIR}/${UUID}"
DEST="${HOME}/.local/share/gnome-shell/extensions/${UUID}"
LEGACY_DEST="${HOME}/.local/share/gnome-shell/extensions/${LEGACY_UUID}"
SCHEMA_DEST="${DEST}/schemas"
SETTING_KEYS=(
  panel-provider
  enabled-providers
  allow-browser-cookies
  allow-custom-endpoints
)

require_command() {
  if ! command -v "$1" >/dev/null 2>&1; then
    echo "$1 is required to install ${UUID}." >&2
    exit 1
  fi
}

remove_extension_from_list() {
  local key="$1" uuid="$2" current next first later only
  current="$(gsettings get org.gnome.shell "${key}")"
  first="'${uuid}', "
  later=", '${uuid}'"
  only="'${uuid}'"
  next="${current//${first}/}"
  next="${next//${later}/}"
  next="${next//${only}/}"
  if [[ "${next}" != "${current}" ]]; then
    gsettings set org.gnome.shell "${key}" "${next}"
  fi
}

require_command remaining
require_command gnome-extensions
require_command gsettings
require_command glib-compile-schemas

if ! remaining --version 2>/dev/null | grep -Eq '^remaining [0-9]'; then
  echo "The remaining CLI is missing or incompatible. Run: cargo install --locked --path ." >&2
  exit 1
fi

if [[ ! -d "${SOURCE}" ]]; then
  echo "Extension source not found at ${SOURCE}." >&2
  exit 1
fi

legacy_panel=""
declare -A previous_settings=()
if [[ -f "${SCHEMA_DEST}/gschemas.compiled" ]]; then
  for key in "${SETTING_KEYS[@]}"; do
    value="$(gsettings --schemadir "${SCHEMA_DEST}" get "${PREVIOUS_SCHEMA_ID}" "${key}" 2>/dev/null || true)"
    if [[ -n "${value}" ]]; then
      previous_settings["${key}"]="${value}"
    fi
  done
fi

if [[ -f "${LEGACY_DEST}/schemas/gschemas.compiled" ]]; then
  legacy_panel="$(gsettings --schemadir "${LEGACY_DEST}/schemas" get "${LEGACY_SCHEMA_ID}" panel-provider 2>/dev/null || true)"
  legacy_panel="${legacy_panel#\'}"
  legacy_panel="${legacy_panel%\'}"
fi

if gnome-extensions info "${LEGACY_UUID}" >/dev/null 2>&1; then
  gnome-extensions disable "${LEGACY_UUID}" >/dev/null 2>&1 || true
fi
remove_extension_from_list enabled-extensions "${LEGACY_UUID}"

rm -rf "${DEST}"
mkdir -p "${DEST}"
cp -a "${SOURCE}/." "${DEST}/"
glib-compile-schemas --strict "${SCHEMA_DEST}"

migrated_panel=false
for key in "${SETTING_KEYS[@]}"; do
  if [[ -n "${previous_settings[${key}]+set}" ]]; then
    gsettings --schemadir "${SCHEMA_DEST}" set "${SCHEMA_ID}" "${key}" "${previous_settings[${key}]}"
    if [[ "${key}" == "panel-provider" ]]; then
      migrated_panel=true
    fi
  fi
done

if [[ "${migrated_panel}" == false ]]; then
  case "${legacy_panel}" in
    codex|claude|zai|ollama|opencode-go|minimax|antigravity)
      gsettings --schemadir "${SCHEMA_DEST}" set "${SCHEMA_ID}" panel-provider "${legacy_panel}"
      ;;
  esac
fi

remove_extension_from_list disabled-extensions "${LEGACY_UUID}"
remove_extension_from_list disabled-extensions "${UUID}"

if [[ -d "${LEGACY_DEST}" ]]; then
  rm -rf "${LEGACY_DEST}"
fi

# Deliberately NOT enabled here: enabling immediately after replacing the
# files of an already-loaded extension mixes old cached modules with new code
# in the running Shell, which can destabilize the whole session.
echo "Installed ${UUID}."
if [[ "$(gsettings get org.gnome.shell disable-user-extensions)" == "true" ]]; then
  echo "Note: user extensions are globally disabled. To allow them, run:"
  echo "  gsettings set org.gnome.shell disable-user-extensions false"
fi
echo "To finish, log out and back in (loads the new code safely), then run:"
echo "  gnome-extensions enable ${UUID}"
