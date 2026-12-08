# Drives a classic Windows desktop app from OUTSIDE, the way a user's hands would reach
# it: by finding its window and sending its controls the standard window messages
# (set text, pick a list entry, press a button). Everything used ships with Windows;
# nothing is installed. It starts the app itself and only ever touches the window of
# the process it started.
#
#   drive.ps1 -App form.ps1 -Mode snapshot           list the controls a user would see
#   drive.ps1 -App form.ps1 -Mode run  < steps.json  perform the steps, then report
#
# Controls are named the way a person names them: a text field or list by the label in
# front of it, a button or checkbox by its own caption.
#
# Steps are JSON: [{"do":"type","control":"Amount (USD)","text":"42.5"},
# {"do":"select","control":"Category","option":"Meals"},
# {"do":"toggle","control":"..."}, {"do":"click","control":"Submit"}].
# The report (JSON on stdout) holds, per step, whether it worked; what every control
# shows afterwards; and the record the app itself saved, if it saved one.
param(
    [Parameter(Mandatory = $true)][string]$App,
    [ValidateSet("snapshot", "run")][string]$Mode = "run"
)
$ErrorActionPreference = "Stop"
Add-Type -TypeDefinition @"
using System;
using System.Collections.Generic;
using System.Runtime.InteropServices;
using System.Text;
public static class Win {
    public delegate bool EnumProc(IntPtr h, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumWindows(EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern bool EnumChildWindows(IntPtr p, EnumProc f, IntPtr l);
    [DllImport("user32.dll")] static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
    [DllImport("user32.dll")] static extern bool IsWindowVisible(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] static extern int GetClassName(IntPtr h, StringBuilder s, int n);
    [DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int i);
    [DllImport("user32.dll")] public static extern int GetDlgCtrlID(IntPtr h);
    [DllImport("user32.dll")] public static extern IntPtr GetParent(IntPtr h);
    [DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr h, int m, IntPtr w, IntPtr l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr h, int m, IntPtr w, string l);
    [DllImport("user32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr SendMessage(IntPtr h, int m, IntPtr w, StringBuilder l);
    public static IntPtr TopWindow(uint pid) {
        IntPtr found = IntPtr.Zero;
        EnumWindows((h, l) => { uint p; GetWindowThreadProcessId(h, out p);
            if (p == pid && IsWindowVisible(h) && !Class(h).Contains("Console")) { found = h; return false; } return true; }, IntPtr.Zero);
        return found;
    }
    public static List<IntPtr> Children(IntPtr parent) {
        var list = new List<IntPtr>();
        EnumChildWindows(parent, (h, l) => { if (IsWindowVisible(h)) list.Add(h); return true; }, IntPtr.Zero);
        return list;
    }
    public static string Class(IntPtr h) { var s = new StringBuilder(256); GetClassName(h, s, 256); return s.ToString(); }
    public static string Text(IntPtr h) {
        int n = (int)SendMessage(h, 0x000E, IntPtr.Zero, IntPtr.Zero);          // WM_GETTEXTLENGTH
        var s = new StringBuilder(n + 2); SendMessage(h, 0x000D, (IntPtr)(n + 1), s); return s.ToString();  // WM_GETTEXT
    }
    public static string ListEntry(IntPtr h, int i) {
        int n = (int)SendMessage(h, 0x0149, (IntPtr)i, IntPtr.Zero);            // CB_GETLBTEXTLEN
        var s = new StringBuilder(n + 2); SendMessage(h, 0x0148, (IntPtr)i, s); return s.ToString();        // CB_GETLBTEXT
    }
}
"@

$saved = Join-Path ([System.IO.Path]::GetTempPath()) ("iris-claim-" + [System.IO.Path]::GetRandomFileName() + ".json")
# (The console is hidden through the powershell argument, not through Start-Process: the
# latter would also hide the first window the app shows.)
$proc = Start-Process powershell -PassThru -ArgumentList @("-NoProfile", "-WindowStyle", "Hidden", "-ExecutionPolicy", "Bypass", "-File", "`"$App`"", "-Out", "`"$saved`"")
try {
    $win = [IntPtr]::Zero
    foreach ($i in 1..100) {
        $win = [Win]::TopWindow([uint32]$proc.Id)
        if ($win -ne [IntPtr]::Zero) { break }
        Start-Sleep -Milliseconds 100
    }
    if ($win -eq [IntPtr]::Zero) { throw "the app window did not appear" }
    Start-Sleep -Milliseconds 300

    # What a user sees, in order: each control with its kind and its human name.
    function Get-Controls {
        $list = @()
        $label = ""
        foreach ($h in [Win]::Children($win)) {
            $class = [Win]::Class($h).ToUpper()
            $text = [Win]::Text($h)
            if ($class -match "STATIC") {
                if ($label -ne "") { $list += [pscustomobject]@{ kind = "text"; name = $label; h = [IntPtr]::Zero } }
                $label = $text
                continue
            }
            if ($class -match "EDIT") { $list += [pscustomobject]@{ kind = "field"; name = $label; h = $h }; $label = "" }
            elseif ($class -match "COMBOBOX") { $list += [pscustomobject]@{ kind = "list"; name = $label; h = $h }; $label = "" }
            elseif ($class -match "BUTTON") {
                $style = [Win]::GetWindowLong($h, -16) -band 0xF
                $kind = if ($style -in 2, 3, 5, 6) { "checkbox" } else { "button" }
                $list += [pscustomobject]@{ kind = $kind; name = $text; h = $h }
            }
        }
        if ($label -ne "") { $list += [pscustomobject]@{ kind = "text"; name = $label; h = [IntPtr]::Zero } }
        $list
    }
    function Get-Options($h) {
        $n = [int][Win]::SendMessage($h, 0x0146, [IntPtr]::Zero, [IntPtr]::Zero)   # CB_GETCOUNT
        $out = @()
        for ($i = 0; $i -lt $n; $i++) { $out += [Win]::ListEntry($h, $i) }
        , $out
    }
    function Read-Control($c) {
        switch ($c.kind) {
            "checkbox" { if ([int][Win]::SendMessage($c.h, 0x00F0, [IntPtr]::Zero, [IntPtr]::Zero) -eq 1) { "checked" } else { "unchecked" } }   # BM_GETCHECK
            "text" { $c.name }
            default { [Win]::Text($c.h) }
        }
    }
    function Find-Control([string]$name, [string]$kind) {
        $all = @(Get-Controls | Where-Object { $_.kind -ne "text" -and $_.name -eq $name })
        if ($all.Count -eq 0) { throw "there is no control named `"$name`"" }
        $c = $all[0]
        if ($c.kind -ne $kind) { throw "`"$name`" is a $($c.kind), not a $kind" }
        $c
    }

    if ($Mode -eq "snapshot") {
        $lines = @("window `"" + [Win]::Text($win) + "`"")
        foreach ($c in Get-Controls) {
            $line = "{0} `"{1}`"" -f $c.kind, $c.name
            if ($c.kind -eq "list") { $line += " with options: " + (((Get-Options $c.h) | ForEach-Object { "`"$_`"" }) -join ", ") }
            if ($c.kind -eq "field" -or $c.kind -eq "checkbox") { $line += " (now: " + (Read-Control $c) + ")" }
            $lines += $line
        }
        $lines -join "`n"
        return
    }

    $steps = [Console]::In.ReadToEnd() | ConvertFrom-Json
    $results = @()
    [void][Win]::SetForegroundWindow($win)
    foreach ($s in @($steps)) {
        $r = [ordered]@{ ok = $true; error = "" }
        try {
            switch ([string]$s.do) {
                "type" {
                    $c = Find-Control $s.control "field"
                    [void][Win]::SendMessage($c.h, 0x000C, [IntPtr]::Zero, [string]$s.text)          # WM_SETTEXT
                }
                "select" {
                    $c = Find-Control $s.control "list"
                    $i = [int][Win]::SendMessage($c.h, 0x0158, [IntPtr](-1), [string]$s.option)       # CB_FINDSTRINGEXACT
                    if ($i -lt 0) { throw "`"$($s.control)`" has no option `"$($s.option)`"" }
                    [void][Win]::SendMessage($c.h, 0x014E, [IntPtr]$i, [IntPtr]::Zero)               # CB_SETCURSEL
                    $id = [Win]::GetDlgCtrlID($c.h) -band 0xFFFF
                    [void][Win]::SendMessage([Win]::GetParent($c.h), 0x0111, [IntPtr]((1 -shl 16) -bor $id), $c.h)   # WM_COMMAND / CBN_SELCHANGE
                }
                "toggle" {
                    $c = Find-Control $s.control "checkbox"
                    [void][Win]::SendMessage($c.h, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero)            # BM_CLICK
                }
                "click" {
                    $c = Find-Control $s.control "button"
                    [void][Win]::SendMessage($c.h, 0x00F5, [IntPtr]::Zero, [IntPtr]::Zero)            # BM_CLICK
                }
                default { throw "unknown action `"$($s.do)`"" }
            }
            Start-Sleep -Milliseconds 100
        } catch {
            $r.ok = $false
            $r.error = $_.Exception.Message
        }
        $results += $r
    }
    Start-Sleep -Milliseconds 200
    $shown = [ordered]@{}
    $messages = @()
    foreach ($c in Get-Controls) {
        if ($c.kind -eq "text") { $messages += $c.name }
        elseif ($c.kind -ne "button") { $shown[$c.name] = [string](Read-Control $c) }
    }
    $record = $null
    if (Test-Path $saved) { $record = Get-Content $saved -Raw | ConvertFrom-Json }
    [ordered]@{ steps = $results; shown = $shown; messages = $messages; saved = $record } | ConvertTo-Json -Depth 6 -Compress
} finally {
    if (-not $proc.HasExited) { Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue }
    Remove-Item $saved -ErrorAction SilentlyContinue
}
