# Troubleshooting

## Onde estão os logs

| Origem | Local |
|---|---|
| RomP | `logs/romp.log` na [pasta de dados](arquitetura.md#dados-em-disco), mais `romp.1.log` a `romp.4.log`; em *About RomP → Show log* |
| Último jogo | *About RomP → Copy the last game's log* |
| Scripts | `logs/` na raiz do repositório |
| RomM | `docker logs romm` |
| CI | GitHub → Actions |

Para mais detalhe:

```bash
RUST_LOG=romp_netplay=debug,romp_app=debug,info ./RomP-*.AppImage
```

O log para de crescer em 20 MB. Ele pode ter o endereço do servidor e nomes de jogos: revise antes
de compartilhar.

## Netplay

| Sintoma | Causa provável | O que fazer |
|---|---|---|
| Erro ao abrir a sala, ou sala recusada | RomM 5.5.x sem o patch, ou patch perdido ao recriar o contêiner | Aplique o [patch](servidor-romm.md) e reinicie o RomM |
| Erro de autorização logo após parear | Token revogado ou sem permissão | Pareie de novo nas configurações |
| Tempo esgotado ao conectar | Proxy sem WebSocket em `/netplay/socket.io/` | Ajuste o proxy ([exemplo](servidor-romm.md#rede)) |
| Entra na sala, mas o vídeo não aparece; `WebRTC peer state changed` termina em `failed` | NAT restritivo ou CGNAT | Configure TURN no RomM |
| Sala não aparece no lobby global | O lobby parte dos jogos em atividade no RomM | Procure pela página do jogo; use *Refresh* |
| HUD mostra `CPU · OpenH264` com GPU disponível | `ffmpeg` ausente ou sem o encoder | Instale o `ffmpeg`; confira com `ffmpeg -encoders \| grep h264`; reinicie o RomP |
| VA-API não é detectada em máquina com duas GPUs | O RomP só usa `/dev/dri/renderD128` | Sem solução por configuração hoje |
| Imagem travando ou borrada | Banda de upload do Host insuficiente | Reduza *Stream quality*; cada Guest consome a taxa inteira |
| Guest quase sem som | O volume do Guest começa em 20% | Aumente *Volume* |
| Ninguém ouve o microfone | Ele começa desligado, ou o *Noise gate* está alto | Ligue *Mic*, escolha *Microphone*, reduza o *Noise gate* |
| Navegador não oferece microfone | Página sem HTTPS | Sirva o RomM por HTTPS |
| Controle do Host interfere no do Guest | Mesma porta nos dois | As portas dos Guests têm prioridade; mude a porta local |

Linhas úteis no log: `Netplay Host room opened`, `Creating WebRTC peer for guest`,
`WebRTC peer state changed`, `Detected hardware H.264 encoder`, `falling back to CPU`,
`signaling disconnected`.

Para isolar GPU: `ROMP_NETPLAY_DISABLE_HW=1`. Para isolar o servidor: exemplo `probe` em
[netplay.md](netplay.md#testar-só-a-sinalização).

## Aplicativo

| Sintoma | O que fazer |
|---|---|
| AppImage não abre e cita FUSE | `--appimage-extract-and-run`, ou `sudo apt install fuse3` |
| `GLIBC_2.xx not found` | Sistema mais antigo que o Ubuntu 22.04, ou binário compilado em sistema mais novo. Use o da página de Releases |
| Janela não abre no X11 | `scripts/instalar-ambiente.sh --so-executar` |
| `romp-runner` não encontrado | Ele precisa estar na mesma pasta que o `romp`. No repositório, rode `scripts/compilar.sh --so-binarios` |
| Jogo fecha ao iniciar | *Show details* na janela do jogo mostra o erro do emulador |
| `landlock unsupported by this kernel` | Só um aviso: o emulador roda sem sandbox |
| `Vulkan is unavailable` | Atualize o driver e instale `libvulkan1` |

## Compilação e scripts

| Sintoma | O que fazer |
|---|---|
| `Faltam: cmake ...` | `scripts/instalar-ambiente.sh` |
| `Could not find ... .pc` ou `pkg-config` falhou | Falta um pacote `-dev`: `scripts/instalar-ambiente.sh --verificar` |
| `compilar.sh` saiu com código 2 | Os binários existem; procure `Não gerado` no log |
| `encodes_snes_rgba_frame...` ou `roundtrips_h264...` falham com `None` | Máquina com GPU: rode com `ROMP_NETPLAY_DISABLE_HW=1` |
| `translations-check` mostra muitas diferenças | Rode com `LC_ALL=C` |
| `criar-release.sh` lista problemas | Cada linha diz a correção; nada foi publicado |
| Workflow Release falhou | [Release que falhou](compilacao-e-release.md#release-que-falhou) |

## Problemas conhecidos

Conferidos em 2026-12-22:

- **A atualização automática aponta para o upstream.** `updates.rs` consulta `RompEmu/RomP`, e o
  AppImage traz o mesmo endereço no zsync. Quando o RomP original lançar uma versão maior que a
  deste fork, o app vai oferecer uma atualização **sem Netplay**. Até isso mudar, recuse o aviso e
  baixe em [Releases](https://github.com/rhellxt/RomP-Netplay/releases).
- **`v0.25.0-netplay.23` tem tag, mas não tem release:** o job do macOS foi cancelado e a publicação
  não rodou. A última release publicada é a `netplay.19`.
- **O CI da `main` falha em `translations-check`:** `romp-app.pot` está desatualizado em seis linhas
  de referência. `LC_ALL=C make translations` corrige.
- **Dois testes de H.264 falham em máquinas com encoder de GPU** (veja a tabela acima).
- **O emulador não tem a rede bloqueada no Linux nem no Windows**, só no macOS
  ([detalhes](arquitetura.md#sandbox-do-emulador)).
