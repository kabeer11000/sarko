#!/usr/bin/env bash
# Import a WebGPU CTS subset (gpuweb/cts, built for WPT) into
# spikes/blitz-arena/tests/wpt/sarko-webgpu/ (the `sarko-` prefix survives import.sh).
#   scripts/wpt/webgpu-cts.sh [cts commit]      (run from a worktree root)
# Builds out-wpt on the Linux VM (ssh alias sarko-linux; node in ~/node), then copies the
# runtime, the shared helpers and only the spec files listed in SPECS. The CTS commit lands in
# sarko-webgpu/UPSTREAM. Test URLs: sarko-webgpu/cts.https.html?q=webgpu:<spec>:* (listed in
# tests/wpt/sarko-manifest-extra.txt). Scores: tasks/conformance.md.
set -euo pipefail
host="${SARKO_LINUX_VM:-sarko-linux}"
rev="${1:-main}"
dest=spikes/blitz-arena/tests/wpt/sarko-webgpu
SPECS="api/operation/adapter/requestDevice api/operation/adapter/requestAdapter api/operation/buffers/map
api/operation/buffers/map_ArrayBuffer api/operation/buffers/createBindGroup api/operation/command_buffer/basic
api/operation/command_buffer/copyBufferToBuffer api/operation/command_buffer/clearBuffer api/operation/compute/basic
api/operation/rendering/basic api/operation/queue/writeBuffer api/operation/onSubmittedWorkDone
api/operation/uncapturederror api/operation/labels api/operation/render_pass/clear_value api/operation/device/lost
api/validation/error_scope api/validation/createBindGroup api/validation/encoding/cmds/copyBufferToBuffer
api/validation/buffer/mapping api/validation/buffer/create api/validation/createTexture api/validation/createSampler
api/validation/queue/writeBuffer idl/constants/flags
api/validation/createBindGroupLayout api/validation/createPipelineLayout api/validation/createView
api/validation/compute_pipeline api/validation/getBindGroupLayout api/validation/debugMarker
api/validation/render_pipeline/depth_stencil_state api/validation/render_pipeline/fragment_state
api/validation/render_pipeline/inter_stage api/validation/render_pipeline/misc
api/validation/render_pipeline/multisample_state api/validation/render_pipeline/overrides
api/validation/render_pipeline/primitive_state api/validation/render_pipeline/shader_module
api/validation/render_pipeline/vertex_state api/validation/encoding/beginComputePass
api/validation/encoding/beginRenderPass api/validation/encoding/encoder_open_state
api/validation/encoding/encoder_state api/validation/encoding/render_bundle
api/validation/encoding/createRenderBundleEncoder api/validation/encoding/cmds/clearBuffer
api/validation/encoding/cmds/compute_pass api/validation/encoding/cmds/copyTextureToTexture
api/validation/encoding/cmds/debug api/validation/encoding/cmds/index_access
api/validation/encoding/cmds/render_pass api/validation/encoding/cmds/setBindGroup
api/validation/render_pass/attachment_compatibility api/validation/render_pass/render_pass_descriptor
api/validation/render_pass/resolve"
ssh "$host" "bash -s -- '$rev' '$(echo $SPECS)'" <<'REMOTE'
set -euo pipefail
rev=$1 specs=$2
export PATH=$HOME/node/bin:$PATH
cd ~
if [ ! -d node ]; then curl -sL https://nodejs.org/dist/v22.12.0/node-v22.12.0-linux-x64.tar.xz | tar -xJ && mv node-v22.12.0-linux-x64 node; fi
if [ ! -d cts/.git ]; then git clone -q https://github.com/gpuweb/cts cts; fi
cd cts && git fetch -q origin "$rev" && git checkout -q FETCH_HEAD
npm ci --no-audit --no-fund >/dev/null 2>&1 && npx grunt wpt >/dev/null
cd out-wpt
# The page loads its runtime by absolute path (/webgpu/...); here it lives under /sarko-webgpu/.
# One URL runs a whole test (hundreds of cases): testharness's long timeout, as WPT's copy has.
sed -e 's#src=/webgpu/common/#src=common/#' -e 's#^<meta charset=utf-8>#&\n<meta name=timeout content=long>#' cts.https.html > /tmp/cts.https.html
# Helpers only (no worker wrappers or web_platform pages), plus the chosen specs.
{ find common external -type f; find webgpu -type f -name '*.js' ! -name '*.spec.js' ! -path 'webgpu/webworker/*' ! -path 'webgpu/web_platform/*'; for s in $specs; do echo "webgpu/$s.spec.js"; done; } > /tmp/cts-files.txt
git -C .. rev-parse HEAD > /tmp/UPSTREAM
tar -cf /tmp/cts-subset.tar -T /tmp/cts-files.txt && tar -rf /tmp/cts-subset.tar -C /tmp cts.https.html UPSTREAM && gzip -f /tmp/cts-subset.tar && mv /tmp/cts-subset.tar.gz /tmp/cts-subset.tgz
REMOTE
rm -rf "$dest" && mkdir -p "$dest"
ssh "$host" cat /tmp/cts-subset.tgz | tar -xzf - -C "$dest"
echo "sarko-webgpu: $(find "$dest" -type f | wc -l) files at $(cat "$dest/UPSTREAM")"
(cd spikes/blitz-arena/tests/wpt && python -I ../../../../scripts/wpt/webgpu-cts-manifest.py)
