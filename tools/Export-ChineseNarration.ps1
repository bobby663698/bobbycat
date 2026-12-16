# SPDX-License-Identifier: AGPL-3.0-or-later
# SPDX-FileCopyrightText: 2026 Jareer Abdullah
param(
    [string]$TextFile,
    [string]$OutputFile
)

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Runtime.WindowsRuntime

$desktop = $PSBoundParameters.Count -eq 0 -and $null -ne $env:BOBBYCAT_SPEECH_TEXT
if ($desktop) {
    $text = $env:BOBBYCAT_SPEECH_TEXT.Trim()
    $speed = [double]::Parse($env:BOBBYCAT_SPEECH_SPEED, [Globalization.CultureInfo]::InvariantCulture)
    if (-not ($speed -ge 0.5 -and $speed -le 2.0)) { throw 'Invalid narration speed.' }
} else {
    if (!$TextFile -or !$OutputFile) { throw 'Specify both TextFile and OutputFile.' }
    $inputPath = (Resolve-Path -LiteralPath $TextFile).ProviderPath
    $outputPath = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($OutputFile)
    if ([IO.Path]::GetExtension($outputPath) -ine '.wav' -or [IO.File]::Exists($outputPath)) {
        throw 'Choose a new .wav file.'
    }
    $text = [IO.File]::ReadAllText($inputPath, [Text.UTF8Encoding]::new($false, $true)).Trim()
}
if ($text.Length -eq 0 -or $text.Length -gt 3000) {
    throw 'Enter a narration segment of 1 to 3000 characters.'
}

$null = [Windows.Media.SpeechSynthesis.SpeechSynthesizer, Windows.Media.SpeechSynthesis, ContentType=WindowsRuntime]
$resultType = [Windows.Media.SpeechSynthesis.SpeechSynthesisStream, Windows.Media.SpeechSynthesis, ContentType=WindowsRuntime]
$voice = [Windows.Media.SpeechSynthesis.SpeechSynthesizer]::AllVoices | Where-Object {
    $_.Language -eq 'zh-CN'
} | Select-Object -First 1
if ($null -eq $voice) {
    if ($desktop) { exit 42 }
    throw 'Windows does not have a Simplified Chinese speech voice installed.'
}

if ($desktop -and $env:BOBBYCAT_SPEECH_VOICE -and $env:BOBBYCAT_SPEECH_VOICE -ne 'system_default') {
    $voice = [Windows.Media.SpeechSynthesis.SpeechSynthesizer]::AllVoices | Where-Object {
        $_.Language -eq 'zh-CN' -and $_.DisplayName -eq ('Microsoft ' + $env:BOBBYCAT_SPEECH_VOICE)
    } | Select-Object -First 1
    if ($null -eq $voice) { exit 43 }
}

$asTask = [System.WindowsRuntimeSystemExtensions].GetMethods() | Where-Object {
    $_.Name -eq 'AsTask' -and $_.IsGenericMethodDefinition -and
    $_.GetParameters().Count -eq 1 -and $_.GetParameters()[0].ParameterType.IsGenericType -and
    $_.GetParameters()[0].ParameterType.GetGenericTypeDefinition().Name -eq ('IAsyncOperation' + [char]96 + '1')
} | Select-Object -First 1
if ($null -eq $asTask) { throw 'Windows speech asynchronous operations are unavailable.' }

$synthesizer = New-Object Windows.Media.SpeechSynthesis.SpeechSynthesizer
if (!$desktop) { $part = $outputPath + '.' + [Guid]::NewGuid().ToString('N') + '.partial' }
$ownsPart = $false
try {
    $synthesizer.Voice = $voice
    if ($desktop) { $synthesizer.Options.SpeakingRate = $speed }
    $task = $asTask.MakeGenericMethod($resultType).Invoke($null, @($synthesizer.SynthesizeTextToStreamAsync($text)))
    if (-not $task.Wait([TimeSpan]::FromSeconds(60))) { throw 'Windows narration generation timed out.' }
    $speech = $task.Result
    try {
        $stream = [IO.WindowsRuntimeStreamExtensions]::AsStreamForRead($speech.GetInputStreamAt(0))
        try {
            if ($desktop -and $env:BOBBYCAT_SPEECH_PREVIEW -eq '1') {
                $player = [System.Media.SoundPlayer]::new($stream)
                try { $player.PlaySync() } finally { $player.Dispose() }
                return
            }
            if ($desktop) {
                $stream.CopyTo([Console]::OpenStandardOutput())
                return
            }
            $output = [IO.File]::Open($part, [IO.FileMode]::CreateNew, [IO.FileAccess]::Write, [IO.FileShare]::None)
            $ownsPart = $true
            try { $stream.CopyTo($output) } finally { $output.Dispose() }
        } finally { $stream.Dispose() }
    } finally { $speech.Dispose() }
    if ((Get-Item -LiteralPath $part).Length -le 44) { throw 'Windows returned an empty narration.' }
    [IO.File]::Move($part, $outputPath)
    $ownsPart = $false
    [pscustomobject]@{ output = $outputPath; language = $voice.Language; voice = $voice.DisplayName } | ConvertTo-Json -Compress
} finally {
    $synthesizer.Dispose()
    if ($ownsPart) { [IO.File]::Delete($part) }
}
