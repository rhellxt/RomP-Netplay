<p align="center">
  <img src="crates/romp-app/ui/icons/app-icon.png" alt="RomP Netplay" width="140">
</p>

<h1 align="center">RomP Netplay</h1>

<p align="center">
  <strong>Netplay por streaming WebRTC para o <a href="https://github.com/RompEmu/RomP">RomP</a>, integrado ao <a href="https://romm.app">RomM</a>.</strong>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/base-RomP%20v0.25.0-blue" alt="Baseado no RomP v0.25.0">
  <img src="https://img.shields.io/badge/netplay-v0.25.0--netplay.24-6f42c1" alt="Versão do Netplay">
  <a href="https://romm.app"><img src="https://img.shields.io/badge/RomM-5.5%2B-8b5cf6" alt="RomM 5.5+"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licen%C3%A7a-GPL--3.0--or--later-green" alt="Licença: GPL-3.0-or-later"></a>
  <img src="https://img.shields.io/badge/estado-prot%C3%B3tipo%20ativo-orange" alt="Estado: protótipo ativo">
</p>

---

> **Sobre o fork:** o RomP Netplay é um fork independente do
> **[RomP](https://github.com/RompEmu/RomP)**, criado por **Beshr Kayali Reinholdsson**, a quem
> pertence todo o crédito pelo aplicativo, pelo emulador isolado, pela interface e pela integração
> com o RomM. Este fork acrescenta o Netplay.

## O que é

O RomP Netplay joga a biblioteca do seu servidor [RomM](https://romm.app) e permite jogar com amigos
pela internet. O **Host** roda o jogo e transmite vídeo e áudio; até três **Guests** assistem e
jogam com os próprios controles. Só o Host precisa da ROM e do emulador.

- Joga com outro RomP (Linux e Windows) ou com o navegador, pelo RomM.
- Vídeo H.264 codificado na GPU, com troca automática para a CPU se ela falhar.
- Chat de texto e de voz, com indicação de quem está falando.
- Lobby com as salas abertas, senha opcional e qualidade ajustável durante o jogo.

> O projeto é um **protótipo ativo**: espere mudanças rápidas e arestas.

![Biblioteca do RomP](docs/screenshots/library.png)

## Instalação

### Só quero jogar

1. Baixe o pacote do seu sistema em **[Releases](https://github.com/rhellxt/RomP-Netplay/releases)**.
2. Linux: `chmod +x RomP-*.AppImage && ./RomP-*.AppImage` (há também `.deb`, `.rpm` e `.tar.gz`).
   Windows: extraia o `.zip` e abra `romp.exe`; no SmartScreen, *Mais informações → Executar assim
   mesmo*.
3. Prepare o [servidor RomM](#servidor-romm).

### Quero instalar o ambiente completo e compilar

Um script instala compiladores, bibliotecas, Rust, FFmpeg e o GitHub CLI (Ubuntu 22.04+ e
Debian 12+):

```bash
git clone https://github.com/rhellxt/RomP-Netplay.git
cd RomP-Netplay
scripts/instalar-ambiente.sh        # instala tudo; pede a senha do sudo
scripts/compilar.sh --executar      # compila e abre o RomP
```

`scripts/instalar-ambiente.sh --verificar` mostra o que falta sem instalar nada. Outras
distribuições, Windows e demais opções: **[docs/instalacao.md](docs/instalacao.md)**.

### Servidor RomM

É preciso um RomM 5.5 ou mais novo. O RomM original não aceita o token do RomP no Netplay, então
escolha uma opção:

- usar o [`romm-arena`](https://github.com/rhellxt/romm-arena), fork do RomM com suporte nativo; ou
- aplicar o patch reversível no seu RomM 5.5.x:

  ```bash
  docker exec -i romm python3 - < scripts/patch_romm_netplay_token.py
  docker restart romm
  ```

O patch também põe um botão **Netplay** no RomM, para entrar nas salas pelo navegador. Proxy, TURN e
como reverter: **[docs/servidor-romm.md](docs/servidor-romm.md)**.

## Como usar

A interface do Netplay ainda está em inglês; os nomes abaixo são os que aparecem na tela.

**Conectar ao RomM:** abra o RomP, informe o endereço do servidor e aprove o pareamento no RomM.

**Ser o Host:**

1. Na página do jogo, escolha **Host & Play**. Com o jogo já aberto: menu → **Netplay (Host)**.
2. Preencha **Room name** e, se quiser, **Room password**. Escolha o número de jogadores e a
   **Stream quality**.
3. Inicie a sala. Você é o P1. O menu mostra os jogadores e o chat.

**Entrar como Guest:**

- No RomP: **Netplay Lobby**, na barra lateral, ou **Netplay…** na página do jogo. Escolha a sala.
- No navegador: botão **Netplay** no menu do RomM.

**Voz:** o microfone começa desligado. No painel **Voice chat**, ligue **Mic**, escolha
**Microphone** e ajuste **Mic volume** e **Noise gate**.

**Som do Guest:** começa em 20%; ajuste em **Volume**.

## Arquitetura

```mermaid
flowchart LR
  Runner["romp-runner<br/>emulador isolado"] -- "quadros e áudio" --> App["romp-app (Host)<br/>interface e WebRTC"]
  App -- "controles" --> Runner
  App -- "sala, sinalização, chat" --- RomM["Servidor RomM"]
  Guest["Guest<br/>RomP ou navegador"] -- "sala, sinalização, chat" --- RomM
  App -- "vídeo, áudio, voz" --> Guest
  Guest -- "controles, voz" --> App
```

O RomM apresenta os jogadores; vídeo, áudio e controles vão direto entre eles. O emulador roda em um
processo separado, com acesso restrito a arquivos, e toda a rede do Netplay fica no aplicativo.

| Crate | Papel |
|---|---|
| `romp-app` | Interface, RomM, saves e telas de Netplay |
| `romp-runner` | Processo isolado do emulador |
| `romp-netplay` | Sinalização, WebRTC, codificação, controles e voz |
| `romp-proto` | Comunicação entre app e runner |
| `romp-libretro`, `romp-cheevos` | Emuladores libretro; RetroAchievements |

Detalhes: **[docs/arquitetura.md](docs/arquitetura.md)** e **[docs/netplay.md](docs/netplay.md)**.

## Compilação e releases

| Script | O que faz |
|---|---|
| `scripts/instalar-ambiente.sh` | Instala o ambiente |
| `scripts/compilar.sh` | Compila e gera AppImage, `.deb`, `.rpm` e `.tar.gz` em `dist/` |
| `scripts/criar-release.sh --ci` | Envia a tag; o GitHub Actions compila Linux e Windows e publica |
| `scripts/criar-release.sh` | Publica os pacotes compilados na sua máquina |

`--simular` confere uma release sem publicar. Passo a passo:
**[docs/compilacao-e-release.md](docs/compilacao-e-release.md)**.

## Troubleshooting

| Problema | Solução rápida |
|---|---|
| Não abre ou não entra na sala | Aplique o patch no RomM de novo e confira WebSocket no proxy |
| Entra, mas sem vídeo | Rede restritiva: configure TURN no RomM |
| Mostra `CPU · OpenH264` com GPU disponível | Instale o `ffmpeg` e reinicie o RomP |
| Vídeo travando | Reduza **Stream quality** |
| AppImage reclama de FUSE | `./RomP-*.AppImage --appimage-extract-and-run` |
| Aviso de nova versão em `netplay.23` ou anterior | Recuse: ele leva ao RomP original, sem Netplay. Baixe em [Releases](https://github.com/rhellxt/RomP-Netplay/releases) |

Os logs ficam em `~/.local/share/Romp/logs/romp.log` (Linux) ou
`%LOCALAPPDATA%\Romp\logs\romp.log` (Windows). Lista completa e problemas conhecidos:
**[docs/troubleshooting.md](docs/troubleshooting.md)**.

## Estado do projeto

| Fase | Entrega | Estado |
|---|---|---|
| 1 | Sinalização e salas do RomM (`romp-netplay`) | ✅ Pronto |
| 2 | Host: 2 a 4 jogadores, senha, streaming para o navegador | ✅ Funcionando |
| 3 | Guest nativo e autenticação por Client Token | ✅ Funcionando |
| 4 | Codificação na GPU, HUD, chat, qualidade ao vivo | ✅ Funcionando |
| 5 | Voz entre RomP e navegador, tela de encerramento, menu sem pausa | 🚧 Em andamento |

## Documentação

[Instalação](docs/instalacao.md) · [Servidor RomM](docs/servidor-romm.md) ·
[Arquitetura](docs/arquitetura.md) · [Netplay](docs/netplay.md) ·
[Desenvolvimento](docs/desenvolvimento.md) ·
[Compilação e release](docs/compilacao-e-release.md) ·
[Troubleshooting](docs/troubleshooting.md) · [Mudanças](CHANGELOG.md) ·
[Privacidade](PRIVACY.md) · [Contribuição](CONTRIBUTING.md)

Modelos de IA: comecem pelo [GEMINI.md](GEMINI.md).

## Créditos

- **[RomP](https://github.com/RompEmu/RomP)**, de Beshr Kayali Reinholdsson: o aplicativo original.
- **[RomM](https://github.com/rommapp/romm)**: gerenciador de ROMs e servidor de sinalização.
- **[EmulatorJS](https://github.com/EmulatorJS/EmulatorJS)**: referência do protocolo de Netplay.

## Licença

Software livre sob a [GNU General Public License](LICENSE), versão 3 ou, a seu critério, qualquer
versão posterior.
