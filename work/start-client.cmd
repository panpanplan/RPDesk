@echo off
rem 用法: start-client.cmd <a|b> <cdp-port>
rem 经 WMI Win32_Process.Create 调用，脱离 Trae 作业对象，GUI 不会被回收。
setlocal
set NAME=%1
set CDPPORT=%2
set ROOT=E:\project\plan\remote-desktop
set RD_DATA_DIR=%ROOT%\work\clients\%NAME%
set WEBVIEW2_USER_DATA_FOLDER=%ROOT%\work\clients\%NAME%\wv-gui
set WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--remote-debugging-port=%CDPPORT%
echo [%DATE% %TIME%] starting client=%NAME% cdp=%CDPPORT% dir=%RD_DATA_DIR% >> "%ROOT%\work\clients\%NAME%\app-console.log"
"%ROOT%\target\release\remote-desktop-app.exe" >> "%ROOT%\work\clients\%NAME%\app-console.log" 2>&1
echo [%DATE% %TIME%] client exited code=%ERRORLEVEL% >> "%ROOT%\work\clients\%NAME%\app-console.log"
