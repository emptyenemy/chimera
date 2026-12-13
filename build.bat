@echo off
REM Portable builds: build.bat [qt|web|cli] [--post-only]. Node 22+ required for qt and web.
REM build.bat ui - only the interface (frontend -> ui/web-next), no Python checks and no exe.
setlocal
cd /d "%~dp0"
set FLAVOR=%~1
if "%FLAVOR%"=="" set FLAVOR=qt
if /I "%FLAVOR%"=="--post-only" (
    set FLAVOR=qt
    goto post
)
if /I "%~2"=="--post-only" goto post
if /I "%FLAVOR%"=="ui" (
    set UI_ONLY=1
    goto frontend
)
if /I "%FLAVOR%"=="qt" goto variant_qt
if /I "%FLAVOR%"=="web" goto variant_web
if /I "%FLAVOR%"=="cli" goto variant_cli
echo [!] Unknown flavor: %FLAVOR%. Use qt, web, cli or ui.
exit /b 2

REM qt - own Chromium (QtWebEngine); web - system WebView2, otherwise an Edge/Chrome tab;
REM cli - commands, TUI and the background host only: no interface, no window engines.
:variant_qt
set VARIANT=--enable-plugin=pyside6 --include-module=ui.backend_qt --include-module=ui.backend_browser --include-data-dir=ui/web-next=ui/web-next --nofollow-import-to=webview,clr_loader,pythonnet
goto frontend
:variant_web
set VARIANT=--include-module=ui.backend_webview --include-module=ui.tray_win32 --include-module=ui.backend_browser --include-data-dir=ui/web-next=ui/web-next --include-package=clr_loader --include-package=pythonnet --include-package=proxy_tools --include-package=bottle --include-package-data=clr_loader --include-package-data=pythonnet --nofollow-import-to=PySide6,shiboken6,ui.backend_qt
goto frontend
:variant_cli
set VARIANT=--include-module=ui.backend_headless --nofollow-import-to=PySide6,shiboken6,webview,clr_loader,pythonnet,proxy_tools,bottle,PIL,ui.backend_qt,ui.backend_webview,ui.backend_browser,ui.browser_window,ui.tray_win32
set NO_FRONTEND=1

:frontend
if defined UI_ONLY goto node_check
python tools\build_env.py
if errorlevel 1 exit /b 1
if defined NO_FRONTEND goto compile
:node_check
where node >nul 2>&1
if errorlevel 1 (
    echo [!] Node 22+ is required to build the interface.
    exit /b 1
)
node -e "if (Number(process.versions.node.split('.')[0]) < 22) process.exit(1)"
if errorlevel 1 exit /b 1
pushd frontend
if defined UI_ONLY if exist node_modules goto ui_build
call npm ci
if errorlevel 1 goto frontend_failed
:ui_build
call npm run build
if errorlevel 1 goto frontend_failed
popd
if defined UI_ONLY (
    echo [ok] Interface built: ui\web-next. Reload the window or browser tab; Python changes need a Chimera restart.
    exit /b 0
)
:compile
for /f "delims=" %%v in ('python -c "from modules.version import VERSION, file_version; print(file_version(VERSION))"') do set FILEVER=%%v
if not defined FILEVER exit /b 1
python tools\set_flavor.py %FLAVOR%
if errorlevel 1 exit /b 1

python -m nuitka ^
    --standalone ^
    --experimental=force-dependencies-pefile ^
    %VARIANT% ^
    --windows-console-mode=attach ^
    --windows-icon-from-ico=assets/logo/chimera.ico ^
    --assume-yes-for-downloads ^
    --output-filename=Chimera.exe ^
    --company-name=Chimera ^
    --product-name=Chimera ^
    --file-version=%FILEVER% ^
    --product-version=%FILEVER% ^
    --output-dir=build/%FLAVOR% ^
    --remove-output ^
    --include-data-dir=modules/locales=modules/locales ^
    --include-data-dir=release-notes=release-notes ^
    --include-data-dir=themes=themes ^
    --include-data-dir=strategies=strategies ^
    --include-data-dir=lists=lists ^
    --include-data-files=strategies/assets=strategies/assets/=*.bin ^
    --include-data-files=modules/dns_providers.json=modules/dns_providers.json ^
    --include-data-files=assets/logo/chimera.ico=assets/logo/chimera.ico ^
    --include-data-dir=assets/flowseal=assets/flowseal ^
    --include-module=contextlib ^
    --include-module=math ^
    --include-package=cryptography ^
    --include-package=certifi ^
    --include-package=httpx ^
    --include-package=httpcore ^
    --include-package=anyio ^
    --include-package=idna ^
    --include-package=h11 ^
    --include-package=h2 ^
    --include-package=hpack ^
    --include-package=hyperframe ^
    --include-module=modules.service ^
    --include-module=modules._build_flavor ^
    --include-package=tui ^
    --include-package=textual ^
    --include-package-data=textual ^
    --include-package=rich ^
    --include-package=markdown_it ^
    --include-package=mdit_py_plugins ^
    --include-package=pygments ^
    --include-package=asyncio ^
    --include-package=logging ^
    --include-package=ctypes ^
    --include-package=urllib ^
    --include-package=http ^
    --include-module=argparse ^
    --include-module=base64 ^
    --include-module=collections ^
    --include-module=dataclasses ^
    --include-module=functools ^
    --include-module=hashlib ^
    --include-module=hmac ^
    --include-module=os ^
    --include-module=random ^
    --include-module=re ^
    --include-module=signal ^
    --include-module=socket ^
    --include-module=ssl ^
    --include-module=string ^
    --include-module=struct ^
    --include-module=sys ^
    --include-module=threading ^
    --include-module=time ^
    --include-module=typing ^
    main.py
set BUILD_RESULT=%ERRORLEVEL%
python tools\set_flavor.py --clear
if not "%BUILD_RESULT%"=="0" exit /b %BUILD_RESULT%

:post
python tools\finish_build.py %FLAVOR%
exit /b %ERRORLEVEL%

:frontend_failed
popd
echo [!] Could not build the interface.
exit /b 1
