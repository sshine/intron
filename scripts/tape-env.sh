#!/usr/bin/env bash
# Register the repository as the project for a VHS capture. The harness treats
# an unregistered directory as Scratchpad by design.
set -euo pipefail
mkdir -p "$XDG_CONFIG_HOME/intron"
printf '{"projects":[{"id":"intron-rs","name":"intron-rs","roots":["%s"]}]}' "$PWD" \
	>"$XDG_CONFIG_HOME/intron/projects.json"
