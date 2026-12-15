# Meiyon Unified Pure-Rust Executive Personal AI & Agentic RPA Platform
Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host "      MEIYON - PURE-RUST PERSONAL AI & RPA PLATFORM       " -ForegroundColor Yellow
Write-Host "==========================================================" -ForegroundColor Cyan
Write-Host "[+] Compiling & Starting Unified Rust Server..." -ForegroundColor Green
Write-Host "[*] RPA Control Center: http://127.0.0.1:8000/control-center" -ForegroundColor Gray
Write-Host "[*] Database: SQLite WAL mode at data/manager.db" -ForegroundColor Gray
Write-Host "----------------------------------------------------------" -ForegroundColor DarkGray

cargo run --release --bin meiyon
