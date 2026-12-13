# Caldec on Windows (WSL2)

> **Untested.** Caldec is built and tested on Linux and macOS, with Unix in
> mind. Under WSL2 it should work, because WSL2 runs a real Linux system, but
> nobody has tested it there yet. Native Windows (without WSL) isn't supported:
> parts of Caldec assume `/` in paths. If you try either, please open an issue
> with what happened.

## 1. Install WSL2

In PowerShell, run as administrator:

```powershell
wsl --install
```

Restart when asked. This installs Ubuntu by default; open it from the Start
menu and create your Linux user. Everything below runs in that Ubuntu
terminal, not in PowerShell.

## 2. Install the build tools

```sh
sudo apt update && sudo apt install -y build-essential git curl
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
source ~/.cargo/env
```

## 3. Build Caldec, on the Linux side

Keep Caldec, and the projects you use it on, in your Linux home folder
(`~/...`), not under `/mnt/c/...`. Windows drives are reached through a slow
file-sharing layer: indexing reads every file, and would be many times
slower there.

```sh
cd ~ && git clone https://github.com/BenHooke/caldec.git caldec && cd caldec
cargo build
echo "alias caldec='$PWD/target/debug/caldec'" >> ~/.bashrc
mkdir -p ~/.local/bin && ln -s "$PWD/target/debug/caldec" ~/.local/bin/caldec
```

The symlink lets coding agents find `caldec` even when their shell doesn't
load your aliases. Ubuntu puts `~/.local/bin` on your `PATH` once it exists;
open a new terminal and check with `caldec --version`.

## 4. Use it with your agent

- **Run the agent inside WSL too**, from the Ubuntu terminal, in your project
  folder. An agent running on Windows can't run the Linux `caldec`.
- **Editors:** VS Code with its WSL extension works on files in WSL directly:
  run `code .` from the Ubuntu terminal.
- **Move existing projects** into WSL by cloning them there (`git clone`),
  rather than copying from a Windows folder.
- **Line endings:** files with Windows line endings (CRLF) are fine. Caldec
  indexes them, and `caldec apply` keeps their line endings when it edits.

Then follow "Try it" in the README.
