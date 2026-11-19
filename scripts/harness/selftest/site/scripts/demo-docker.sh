#!/usr/bin/env bash
# The fixture site's docker script: its first act is the guard.
set -euo pipefail
bash "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../../../lib/docker-guard.sh"
docker ps
