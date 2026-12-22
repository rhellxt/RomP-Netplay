# Instalação

O RomP Netplay é um aplicativo desktop, não um serviço em segundo plano. Para o Netplay ele precisa
de um servidor RomM acessível; veja [servidor-romm.md](servidor-romm.md).

## Usar um binário pronto

Baixe em [Releases](https://github.com/rhellxt/RomP-Netplay/releases).

| Sistema | Arquivo | Como abrir |
|---|---|---|
| Linux | `.AppImage` | `chmod +x RomP-*.AppImage && ./RomP-*.AppImage` |
| Ubuntu/Debian | `.deb` | `sudo apt install ./RomP-*.deb`, depois `romp` |
| Fedora/openSUSE | `.rpm` | `sudo dnf install ./RomP-*.rpm` ou `sudo zypper install ./RomP-*.rpm` |
| Linux | `.tar.gz` | extraia e rode `./romp`; mantenha `romp-runner` e `shaders/` na mesma pasta |
| Windows | `.zip` | extraia e abra `romp.exe`; no SmartScreen, *Mais informações → Executar assim mesmo* |

Os pacotes Linux são x86_64 e pedem glibc 2.35 (Ubuntu 22.04) ou mais nova. Para instalar as
bibliotecas de que o AppImage ou o `.tar.gz` precisam:

```bash
scripts/instalar-ambiente.sh --so-executar
```

Se o AppImage reclamar de FUSE: `./RomP-*.AppImage --appimage-extract-and-run`.

## Preparar o ambiente completo (Linux)

```bash
git clone https://github.com/rhellxt/RomP-Netplay.git
cd RomP-Netplay
scripts/instalar-ambiente.sh        # pede a senha do sudo
scripts/compilar.sh --executar      # compila e abre o RomP
```

| Opção | Efeito |
|---|---|
| (nenhuma) | Compiladores, bibliotecas, Rust, `ffmpeg` e `gh` |
| `--so-executar` | Só as bibliotecas para rodar um binário pronto |
| `--dev` | Acrescenta `cargo-deny`, `typos`, `actionlint`, `zizmor`, `xtr` e `slint-tr-extractor` |
| `--verificar` | Só confere; sai com código 1 se faltar algo obrigatório |

O que o script faz:

- Instala os pacotes `apt` (Ubuntu 22.04+ e Debian 12+). Se o lote falhar, tenta um a um e lista o
  que faltou.
- Instala o Rust pelo `rustup`, com a soma SHA-256 conferida. Um Rust existente é aproveitado.
- Trata `ffmpeg` e `gh` como opcionais: sem `ffmpeg` o vídeo é codificado na CPU; sem `gh` só a
  publicação local de releases fica indisponível.
- Grava tudo em `logs/instalar-ambiente-*.log`. Pode ser repetido sem problema.

Em distribuições sem `apt`, o script mostra a lista de pacotes a instalar e continua com o Rust.

## Windows

Para compilar: Rust (`rustup`), Visual Studio Build Tools com C++, CMake, NASM, Make, 7-Zip e Git
Bash. No Git Bash, `make dist` gera o `.zip` em `dist/`. Sem uma máquina Windows, use o workflow
**Build** no GitHub Actions ([compilacao-e-release.md](compilacao-e-release.md)).

Codificação na GPU: ao abrir a tela de Host sem FFmpeg, o RomP oferece **Download FFmpeg**.
Alternativa: `winget install Gyan.FFmpeg`.

## macOS

O código compila (`make build` em Apple Silicon), mas este fork não publica binários para macOS.
Veja o [CONTRIBUTING.md](../CONTRIBUTING.md).
