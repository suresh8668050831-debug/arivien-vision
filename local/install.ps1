# Installs the Arivien live screen for this Windows user. Safe to run again:
# finished steps and correct downloads are skipped.
param([string]$Data = (Join-Path $HOME 'arivien-webcam'), [switch]$SkipEngine)
$ErrorActionPreference = 'Stop'
$repo = Split-Path $PSScriptRoot -Parent
function Stop-Setup($text) { Write-Host "`nSTOPPED: $text" -ForegroundColor Red; exit 1 }
function Write-Step($text) { Write-Host "`n== $text" -ForegroundColor Cyan }

Write-Step 'Checking this PC'
$py = $null
foreach ($try in @('py -3.13', 'py -3.12', 'python')) {
    $exe, $arg = $try.Split(' ')
    if (-not (Get-Command $exe -ErrorAction SilentlyContinue)) { continue }
    $list = @($arg | Where-Object { $_ }) + @('-c', 'import sys; print(sys.version_info[0]*100+sys.version_info[1])')
    try { $v = & $exe @list } catch { $v = 0 }
    if ($v -in '311', '312', '313') { $py = @($exe) + @($arg | Where-Object { $_ }); break }
}
if (-not $py) { Stop-Setup 'Python 3.13 is needed. Get it from python.org, then run install.bat again.' }
$drive = (New-Item -ItemType Directory -Force $Data).PSDrive
if ($drive.Free -lt 5GB -and -not (Test-Path "$Data\models\minicpm\model.gguf")) { Stop-Setup 'At least 5 GB of free disk space is needed.' }
if (-not $SkipEngine) {
    $ok = $false
    if (Get-Command wsl.exe -ErrorAction SilentlyContinue) { & wsl.exe -d Ubuntu -- true; $ok = $LASTEXITCODE -eq 0 }
    if (-not $ok) { Stop-Setup "WSL Ubuntu is needed. Open PowerShell as administrator, run:  wsl --install -d Ubuntu`nRestart the PC, open Ubuntu once to choose a user name, then run install.bat again." }
}

Write-Step 'Python packages'
$venv = "$Data\venv2"
if (-not (Test-Path "$venv\Scripts\python.exe")) {
    $rest = @($py | Select-Object -Skip 1) + @('-m', 'venv', $venv)
    & $py[0] @rest
    if ($LASTEXITCODE) { Stop-Setup 'Python could not create its folder.' }
}
& "$venv\Scripts\python.exe" -m pip install -q --disable-pip-version-check -r "$PSScriptRoot\vision\requirements.txt"
if ($LASTEXITCODE) { Stop-Setup 'The Python packages did not install. Check the internet connection and try again.' }

Write-Step 'AI models (about 2.2 GB the first time)'
$hf = 'https://huggingface.co'
$clip = "$hf/Xenova/clip-vit-base-patch16/resolve/main"
$mini = "$hf/openbmb/MiniCPM-V-4.7-1B-gguf/resolve/main"
$files = @(
    @('models\rfdetr_m.onnx', "$hf/onnx-community/rfdetr_medium-ONNX/resolve/main/onnx/model.onnx", '768928acf337ac86d069c9d55a929e11e563c1e1d272a3ffc9366248d66b2654'),
    @('models\clip\vision.onnx', "$clip/onnx/vision_model_fp16.onnx", '3e261924f7d66d04f10bb131f7f212162d9ee82199544771aa2dd318bb7e2b7b'),
    @('models\clip\text.onnx', "$clip/onnx/text_model_fp16.onnx", '9e423931894ecbfc018894006883082edf010fce63f9cba02ffb6659582d8101'),
    @('models\clip\tokenizer.json', "$clip/tokenizer.json", '72ed5c96db5729294468543e4bc75fce14ca63f58e37300290189ba1c1e52b85'),
    @('models\minicpm\model.gguf', "$mini/MiniCPM-V-4_7-1B-Q4_K_M.gguf", 'f18f594747e5317ab490cff9c06339c9cfb89acbe2f02ebc48a4e167bc23576d'),
    @('models\minicpm\eyes.gguf', "$mini/mmproj-model-f16.gguf", 'fb9cc047a3cdad5317fd8433a4aeda2d22f00f02ca4bd93b34ad84165b25a900'),
    @('runner\r.zip', 'https://github.com/ggml-org/llama.cpp/releases/download/b13368/llama-b13368-bin-win-vulkan-x64.zip', '77549767d85ad0fa04d8c5823394baad7b24ee032e2f444b065c65d51e125a07')
)
foreach ($f in $files) {
    $to = Join-Path $Data $f[0]
    if ($f[0] -eq 'runner\r.zip' -and (Test-Path "$Data\runner\bin\llama-server.exe")) { continue }
    if ((Test-Path $to) -and (Get-FileHash $to -Algorithm SHA256).Hash -eq $f[2]) { Write-Host "already here: $($f[0])"; continue }
    New-Item -ItemType Directory -Force (Split-Path $to) | Out-Null
    Write-Host "downloading: $($f[0])"
    & curl.exe -fL --retry 3 --progress-bar -o "$to.part" $f[1]
    if ($LASTEXITCODE) { Stop-Setup "Could not download $($f[0]). Run install.bat again to continue." }
    if ((Get-FileHash "$to.part" -Algorithm SHA256).Hash -ne $f[2]) { Remove-Item "$to.part"; Stop-Setup "$($f[0]) did not match its checksum, so it was deleted. Run install.bat again." }
    Move-Item -Force "$to.part" $to
}
if (Test-Path "$Data\runner\r.zip") {
    Expand-Archive "$Data\runner\r.zip" "$Data\runner\bin" -Force
    Remove-Item "$Data\runner\r.zip"
}

if (-not $SkipEngine) {
    Write-Step 'Alert engine (inside WSL Ubuntu)'
    & wsl.exe -d Ubuntu --cd $repo -- bash local/setup-engine.sh
    if ($LASTEXITCODE) { Stop-Setup 'The alert engine did not build. The lines above say why.' }
}
Write-Host "`nDONE. Double-click start.bat in the 'local' folder." -ForegroundColor Green
