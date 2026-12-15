param(
    [string]$MacHost = "edwinh@edmacbook-air.lan",
    [string]$SshKey = "$HOME\uuelite"
)
$ErrorActionPreference = 'Stop'
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../..')).Path
$out = Join-Path $repo ('results/' + (Get-Date -Format 'yyyyMMdd-HHmmss') + '-p3-codec')
New-Item -ItemType Directory -Path $out | Out-Null

& (Join-Path $repo 'target/release/windows-present-probe.exe') --codec-verify | Set-Content -Encoding UTF8 (Join-Path $out 'windows-hlsl-verify.json')
if ($LASTEXITCODE -ne 0) { throw "Windows HLSL codec verification failed; see $out" }

ssh -i $SshKey -o BatchMode=yes $MacHost 'cd ~/Projects/uuElite && ./target/release/macos-capture-probe --codec-verify' | Set-Content -Encoding UTF8 (Join-Path $out 'macos-metal-verify.json')
if ($LASTEXITCODE -ne 0) { throw "macOS Metal codec verification failed; see $out" }

@'
set -e
cd ~/Projects/uuElite
tmp_out="/tmp/p3-live-codec.json"
tmp_err="/tmp/p3-live-codec.stderr"
rm -f "$tmp_out" "$tmp_err"
open -n -W "uuElite Capture Probe.app" --stdout "$tmp_out" --stderr "$tmp_err" --args --codec-live
cat "$tmp_out"
'@ | ssh -i $SshKey -o BatchMode=yes $MacHost "tr -d '\r' | bash -s" | Set-Content -Encoding UTF8 (Join-Path $out 'macos-metal-live-cvcache.json')
if ($LASTEXITCODE -ne 0) { throw "macOS live CVMetalTextureCache verification failed; see $out" }

Write-Output $out
