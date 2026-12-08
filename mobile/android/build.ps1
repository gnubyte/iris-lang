# Package an Iris web build as an Android app, with the Android SDK tools only
# (no Gradle, no libraries):
#
#   iris build examples/todo.iris --target web -o dist/todo.html
#   mobile/android/build.ps1 -Html dist/todo.html -Label "Iris Todo" -Out dist/todo.apk
#
# Needs: an Android SDK (build-tools + one platform) and a JDK. Both are found
# automatically in the usual places, or set ANDROID_HOME and JAVA_HOME.
param(
    [Parameter(Mandatory = $true)][string]$Html,
    [string]$Label = "Iris App",
    [string]$Out = "app.apk"
)
$ErrorActionPreference = "Stop"
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } else { "$env:LOCALAPPDATA\Android\Sdk" }
if (-not (Test-Path $sdk)) { throw "Android SDK not found (set ANDROID_HOME)" }
$tools = (Get-ChildItem "$sdk\build-tools" | Sort-Object Name | Select-Object -Last 1).FullName
$platformDir = Get-ChildItem "$sdk\platforms" | Sort-Object Name | Select-Object -Last 1
$androidJar = Join-Path $platformDir.FullName "android.jar"
$targetSdk = ($platformDir.Name -replace "android-", "") -replace "\..*", ""
$jdk = if ($env:JAVA_HOME) { $env:JAVA_HOME } else { "C:\Program Files\Android\Android Studio\jbr" }
if (-not (Test-Path "$jdk\bin\javac.exe")) { throw "JDK not found (set JAVA_HOME)" }
$env:JAVA_HOME = $jdk
$env:PATH = "$jdk\bin;$env:PATH"

$ErrorActionPreference = "Continue"   # native tools write notes to stderr; exit codes are checked below
$work = Join-Path ([System.IO.Path]::GetTempPath()) ("iris-apk-" + [System.IO.Path]::GetRandomFileName())
New-Item -ItemType Directory -Force "$work\assets", "$work\classes", "$work\dex" | Out-Null
try {
    Copy-Item $Html "$work\assets\app.html"
    (Get-Content "$here\AndroidManifest.xml" -Raw).Replace("@APP_LABEL@", $Label).Replace("@TARGET_SDK@", $targetSdk) |
        Set-Content -Encoding utf8 "$work\AndroidManifest.xml"

    & "$tools\aapt2.exe" link -o "$work\base.apk" --manifest "$work\AndroidManifest.xml" -I $androidJar -A "$work\assets"
    if ($LASTEXITCODE -ne 0) { throw "aapt2 failed" }
    & "$jdk\bin\javac.exe" -nowarn --release 11 -classpath $androidJar -d "$work\classes" "$here\MainActivity.java"
    if ($LASTEXITCODE -ne 0) { throw "javac failed" }
    $classes = (Get-ChildItem "$work\classes" -Recurse -Filter *.class).FullName
    & "$tools\d8.bat" --release --min-api 26 --lib $androidJar --output "$work\dex" @classes
    if ($LASTEXITCODE -ne 0) { throw "d8 failed" }
    Push-Location "$work\dex"
    & "$jdk\bin\jar.exe" uf "$work\base.apk" classes.dex
    Pop-Location
    if ($LASTEXITCODE -ne 0) { throw "adding classes.dex failed" }
    & "$tools\zipalign.exe" -f 4 "$work\base.apk" "$work\aligned.apk"
    if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

    # A development signing key, created once and reused so that a rebuilt app installs over
    # the previous build. Sign with your own key to publish.
    $ks = "$here\dev.keystore"
    if (-not (Test-Path $ks)) { cmd /c "`"$jdk\bin\keytool.exe`" -genkeypair -keystore `"$ks`" -storepass irisdev -keypass irisdev -alias dev -keyalg RSA -keysize 2048 -validity 3650 -dname `"CN=Iris development`" >nul 2>nul"
        if ($LASTEXITCODE -ne 0) { throw "keytool failed" } }
    & "$tools\apksigner.bat" sign --ks $ks --ks-pass pass:irisdev --key-pass pass:irisdev --out $Out "$work\aligned.apk"
    if ($LASTEXITCODE -ne 0) { throw "apksigner failed" }
    Remove-Item "$Out.idsig" -ErrorAction SilentlyContinue
    "{0}  ({1:N0} bytes)" -f (Resolve-Path $Out), (Get-Item $Out).Length
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}
