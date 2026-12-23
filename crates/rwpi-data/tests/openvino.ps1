# Called only by the Windows NPU test. The wheel carries the native runtime,
# its plugins and TBB together. No Python installation is needed.
param(
    [Parameter(Mandatory)][string] $Cache,
    [Parameter(Mandatory)][string] $Destination
)
$ErrorActionPreference = 'Stop'
$url = 'https://files.pythonhosted.org/packages/ae/4f/8f8da7581d2e96dff8f372cc5fc452799a407789e7a0922abf4e702a2896/openvino-2026.5.1-23908-cp312-cp312-win_amd64.whl'
$sha256 = '4820625a8b4e1070738ada559b0007200e6942fd73694102cef897397a1aa969'
[void][IO.Directory]::CreateDirectory($Cache)
$archive = Join-Path $Cache ([IO.Path]::GetFileName($url))

if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) {
    Write-Host 'npu_memory: downloading OpenVINO 2026.5.1 for Windows x64'
    $download = Join-Path $Cache ([IO.Path]::GetRandomFileName())
    try {
        curl.exe --disable --fail --silent --show-error --retry 2 --max-time 180 --output $download $url
        if ($LASTEXITCODE -ne 0) { throw "OpenVINO download failed (curl $LASTEXITCODE)" }
        if ((Get-FileHash -LiteralPath $download -Algorithm SHA256).Hash -ne $sha256) {
            throw 'OpenVINO download failed SHA-256 verification'
        }
        # Publish only a complete download. Another test may have finished first.
        try { [IO.File]::Move($download, $archive) } catch [IO.IOException] {
            if (-not (Test-Path -LiteralPath $archive -PathType Leaf)) { throw }
        }
    } finally {
        if (Test-Path -LiteralPath $download) { Remove-Item -LiteralPath $download }
    }
}

# Verify cached bytes too. Hold the file open against writes through extraction.
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$stream = [IO.File]::OpenRead($archive)
try {
    if ((Get-FileHash -InputStream $stream -Algorithm SHA256).Hash -ne $sha256) {
        throw "Invalid OpenVINO cache checksum. Remove '$archive' and retry."
    }
    $stream.Position = 0
    $zip = [IO.Compression.ZipArchive]::new($stream)
    try {
        [void][IO.Directory]::CreateDirectory($Destination)
        foreach ($entry in $zip.Entries) {
            if ($entry.FullName -notmatch '^openvino/libs/[^/\\]+\.dll$') { continue }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $Destination $entry.Name))
        }
    } finally { $zip.Dispose() }
} finally { $stream.Dispose() }
