# Stops a running OpenGit (Windows locks the exe while it runs), then builds and starts the new one.
Get-Process -Name opengit -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 300
cargo run --release
