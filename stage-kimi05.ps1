# Leowen 原 Kimi 候选05 正式整合 · Windows stage (v0.2.23, FFmpeg 62 LGPL)
$ErrorActionPreference = "Stop"

$repo    = "E:\bobbycat\Codex工作区\integrate-kimi05-final-9e4a2396"
$version = "0.2.23"
$name    = "BobbyCat-$version-windows-x86_64"
$dir     = Join-Path $repo "stage\$name"

$target  = "E:\b3target\x86_64-pc-windows-msvc\debug"
$exe     = Join-Path $target "bobbycat.exe"
$pkg     = "E:\bobbycat\Codex工作区\Kimi-质量准备-20261210\pkg05"
$ffmpeg  = "C:\Users\27542\deps\ffmpeg-extract\ffmpeg-n8.1.3-9-g29e619e767-win64-lgpl-shared-8.1\bin"
$ort     = "E:\bobbycat\Codex工作区\.batch1-build\ort"
$crt     = "E:\VS\BuildTools\VC\Redist\MSVC\14.44.35112\x64\Microsoft.VC143.CRT"
$whisper = "E:\cargo-target\debug"

if (Test-Path $dir) { Remove-Item -Recurse -Force $dir -Confirm:$false }
New-Item -ItemType Directory -Force $dir | Out-Null

# 1. 主程序
Copy-Item $exe $dir

# 2. FFmpeg 62 七件套
Copy-Item (Join-Path $ffmpeg "*.dll") $dir

# 3. ONNX Runtime + DirectML
Copy-Item (Join-Path $ort "onnxruntime.dll") $dir
Copy-Item (Join-Path $ort "onnxruntime_providers_shared.dll") $dir
Copy-Item (Join-Path $ort "DirectML.dll") $dir

# 4. whisper + ggml 动态模块
Copy-Item (Join-Path $whisper "whisper.dll") $dir
Copy-Item (Join-Path $whisper "ggml*.dll") $dir

# 5. VC++ CRT
Copy-Item (Join-Path $crt "*.dll") $dir

# 6. frei0r 插件（反色 / 亮度 / 对比度）
New-Item -ItemType Directory -Force (Join-Path $dir "frei0r") | Out-Null
Copy-Item (Join-Path $repo "assets\frei0r\*.dll") (Join-Path $dir "frei0r")

# 7. 许可与素材
Copy-Item (Join-Path $repo "LICENSE"), (Join-Path $repo "THIRD_PARTY_NOTICES.md") $dir
New-Item -ItemType Directory -Force (Join-Path $dir "licenses\fonts") | Out-Null
Copy-Item (Join-Path $repo "src\crates\concat-text\fonts\LICENSE-*.txt") (Join-Path $dir "licenses\fonts") -Force
Copy-Item (Join-Path $repo "assets\licenses\GL-Transitions.txt") (Join-Path $dir "licenses")
Copy-Item (Join-Path $repo "assets\licenses\Frei0r") (Join-Path $dir "licenses\Frei0r") -Recurse
Copy-Item (Join-Path $repo "assets\stickers") (Join-Path $dir "stickers") -Recurse

# 8. FFmpeg 62 LGPL 许可补件
New-Item -ItemType Directory -Force (Join-Path $dir "licenses\FFmpeg") | Out-Null
Copy-Item (Join-Path $pkg "licenses\FFmpeg\*") (Join-Path $dir "licenses\FFmpeg") -Force

# 9. 其他运行库声明
New-Item -ItemType Directory -Force (Join-Path $dir "licenses\其他运行库") | Out-Null
Copy-Item (Join-Path $pkg "licenses\其他运行库\*") (Join-Path $dir "licenses\其他运行库") -Force

$dlls = @(Get-ChildItem $dir -Filter *.dll -File -Recurse)
"STAGE=$dir"
"FILES=$(@(Get-ChildItem $dir -File -Recurse).Count)"
"DLLS=$($dlls.Count)"
"FREI0R=$(@(Get-ChildItem (Join-Path $dir 'frei0r') -Filter *.dll -File).Count)"
"AMD63_DLLS=$(@($dlls | Where-Object { $_.Name -match '-63\.dll$' }).Count)"
"EXE_SHA256=$((Get-FileHash (Join-Path $dir 'bobbycat.exe') -Algorithm SHA256).Hash.ToLower())"
