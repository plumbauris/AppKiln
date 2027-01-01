<#
.SYNOPSIS
    Real-machine end-to-end verification runner for AppKiln's 2 blank templates
    and 7 curated open-source recipes (import -> setup -> launch -> install ->
    shortcut launch -> zero-residue uninstall).

.DESCRIPTION
    Runs the ignored live verification suite in `apps/appkilnd/tests/curated_recipes_live.rs`
    against an isolated temporary KilnRoot and isolated temporary Desktop/Start Menu
    directories so your real desktop and `%LOCALAPPDATA%\AppKiln` are never modified.

.PARAMETER Target
    Optional filter matching one or more test names (e.g. `flatnotes`, `omni_tools`,
    `template`, `recipe`). Omit to run all 2 blank templates + 7 curated recipes.

.PARAMETER VerifyRoot
    Pure-ASCII, space-free scratch KilnRoot directory reused across targets so
    downloaded portable runtimes and pnpm/uv caches are shared. Defaults to
    `<repo>\target\ak-verify` (when the repo path is pure ASCII and space-free).

.PARAMETER MirrorPreset
    Network mirror preset passed to appkilnd (`global` or `china`). Default: `global`.

.PARAMETER CleanRoot
    Remove the scratch VerifyRoot directory after verification completes.

.PARAMETER SkipBuild
    Skip building `appkilnd`, `appkiln-runner`, and `appkiln-launcher` before testing.
#>
[CmdletBinding()]
param(
    [string]$Target = "",
    [string]$VerifyRoot = "",
    [ValidateSet("global", "china")]
    [string]$MirrorPreset = "global",
    [switch]$CleanRoot,
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

$repoRoot = Split-Path -Parent $PSScriptRoot
Push-Location $repoRoot

try {
    if ([string]::IsNullOrWhiteSpace($VerifyRoot)) {
        $candidate = Join-Path $repoRoot "target\ak-verify"
        if ($candidate -match '^[\x21-\x7E]+$') {
            $VerifyRoot = $candidate
        } else {
            throw "Default VerifyRoot '$candidate' contains spaces or non-ASCII characters; pass an explicit ASCII, space-free -VerifyRoot path (e.g. -VerifyRoot 'D:\ak-verify')."
        }
    }

    if (-not $SkipBuild) {
        Write-Host "[verify-recipes] Building appkilnd, appkiln-runner, and appkiln-launcher..." -ForegroundColor Cyan
        cargo build --locked -p appkilnd -p appkiln-runner -p appkiln-launcher
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE"
        }
    }

    $allTests = @(
        "live_template_blank_web_vite",
        "live_template_blank_python_gui",
        "live_recipe_omni_tools",
        "live_recipe_mermaid_live_editor",
        "live_recipe_excalidraw",
        "live_recipe_regex_vis",
        "live_recipe_svgomg",
        "live_recipe_icones",
        "live_recipe_flatnotes",
        "live_recipe_datasette",
        "live_recipe_sqlite_web",
        "live_recipe_nextchat",
        "live_recipe_streamlit_llm_examples",
        "live_recipe_customtkinter_showcase",
        "live_recipe_ttkbootstrap_showcase"
    )

    $selected = @(if ([string]::IsNullOrWhiteSpace($Target)) {
        $allTests
    } else {
        $needle = $Target.Trim().Replace("-", "_").ToLowerInvariant()
        $allTests | Where-Object { $_.ToLowerInvariant().Contains($needle) }
    })

    if (-not $selected -or $selected.Count -eq 0) {
        throw "No live verification target matched '$Target'. Available: $($allTests -join ', ')"
    }

    $env:APPKILN_LIVE_VERIFY_ROOT = $VerifyRoot
    $env:APPKILN_LIVE_MIRROR_PRESET = $MirrorPreset

    Write-Host "[verify-recipes] VerifyRoot=$VerifyRoot MirrorPreset=$MirrorPreset Targets=$($selected.Count)" -ForegroundColor Cyan

    $results = @()
    $anyFailed = $false

    foreach ($testName in $selected) {
        $sw = [Diagnostics.Stopwatch]::StartNew()
        Write-Host ""
        Write-Host ">>> Running $testName ..." -ForegroundColor Yellow
        cargo test --locked -p appkilnd --test curated_recipes_live $testName -- --ignored --exact --nocapture --test-threads=1
        $code = $LASTEXITCODE
        $sw.Stop()
        $status = if ($code -eq 0) { "PASS" } else { "FAIL" }
        if ($code -ne 0) {
            $anyFailed = $true
        }
        $results += [pscustomobject]@{
            Target   = $testName
            Status   = $status
            Duration = ("{0:N1}s" -f $sw.Elapsed.TotalSeconds)
        }
    }

    Write-Host ""
    Write-Host "================ Live Recipe Verification Summary ================" -ForegroundColor Cyan
    $results | Format-Table -AutoSize

    if ($CleanRoot -and (Test-Path $VerifyRoot)) {
        Write-Host "[verify-recipes] Cleaning scratch VerifyRoot: $VerifyRoot" -ForegroundColor Cyan
        Remove-Item -Recurse -Force $VerifyRoot
    }

    if ($anyFailed) {
        exit 1
    }
} finally {
    Pop-Location
}
