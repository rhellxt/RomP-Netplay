#!/usr/bin/env bash
# Instala tudo o que é preciso para compilar e executar o RomP Netplay no Linux.
set -uo pipefail
# shellcheck source=scripts/lib/comum.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/comum.sh"

ajuda() {
    cat <<'FIM'
Uso: scripts/instalar-ambiente.sh [opção...]

  (sem opção)     Instala compiladores, bibliotecas, Rust, ffmpeg e gh
  --so-executar   Só o necessário para rodar um binário pronto (sem compilar)
  --dev           Inclui também as ferramentas do `make check`
  --verificar     Não instala nada: mostra o que há e o que falta (sai com 1 se faltar)
  -h, --help      Esta ajuda

Pacotes automáticos em Ubuntu 22.04+/Debian 12+ (apt). Em outras distribuições o script
mostra a lista e continua com o Rust.
FIM
}

MODO=completo
DEV=0
VERIFICAR=0
while [ $# -gt 0 ]; do
    case "$1" in
    --so-executar) MODO=executar ;;
    --dev) DEV=1 ;;
    --verificar) VERIFICAR=1 ;;
    -h | --help)
        ajuda
        exit 0
        ;;
    *)
        ajuda
        echo "Opção desconhecida: $1" >&2
        exit 2
        ;;
    esac
    shift
done

[ "$(uname -s)" = Linux ] || {
    echo "Este script é para Linux. Windows e macOS: veja docs/instalacao.md." >&2
    exit 1
}

# Bibliotecas que o RomP carrega ao abrir a janela, tocar som e desenhar.
EXECUCAO=(ca-certificates fuse3 libasound2 libegl1 libfontconfig1 libgl1 libpulse0 libudev1
    libvulkan1 libwayland-client0 libwayland-egl1 libx11-6 libx11-xcb1 libxcb-xkb1 libxcursor1
    libxi6 libxkbcommon0 libxkbcommon-x11-0 libxrender1)
# Compilação (as -dev são as mesmas de .github/workflows/build.yml) e empacotamento.
COMPILACAO=(build-essential cmake curl git libasound2-dev libegl-dev
    libfontconfig1-dev libpulse-dev libudev-dev libwayland-dev libxkbcommon-dev nasm pkg-config
    python3 appstream patchelf zsync)
# Úteis, mas o RomP funciona sem eles: codificação na GPU e publicação de releases.
OPCIONAIS=(ffmpeg)

RUSTUP_VERSAO=1.28.2
RUSTUP_SHA256_x86_64=20a06e644b0d9bd2fbdbfd52d42540bdde820ea7df86e92e533c073da0cdd43c
RUSTUP_SHA256_aarch64=e3853c5a252fca15252d07cb23a1bdd9377a8c6f3efa01531109281ae47f841c
ACTIONLINT_VERSAO=1.7.12
ACTIONLINT_SHA256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8

OBRIGATORIOS=("${EXECUCAO[@]}")
if [ "$MODO" = completo ]; then
    OBRIGATORIOS+=("${COMPILACAO[@]}")
    OPCIONAIS+=(gh)
fi

instalado() { [[ "$(dpkg-query -W -f='${Status}' "$1" 2>/dev/null)" == *"ok installed"* ]]; }

# LC_ALL=C: em português o apt escreve "Candidato:".
no_repositorio() { [[ "$(LC_ALL=C apt-cache policy "$1" 2>/dev/null)" =~ Candidate:\ [0-9] ]]; }

# No Ubuntu 24.04+ várias bibliotecas ganharam o sufixo t64 (libasound2 -> libasound2t64).
nome_do_pacote() {
    local candidato
    for candidato in "$1" "${1}t64"; do
        if instalado "$candidato" || no_repositorio "$candidato"; then
            echo "$candidato"
            return 0
        fi
    done
    echo "$1"
}

faltando() {
    local p nome
    for p in "$@"; do
        nome=$(nome_do_pacote "$p")
        instalado "$nome" || echo "$nome"
    done
}

como_root() {
    if [ "$(id -u)" -eq 0 ]; then "$@"; else sudo "$@"; fi
}

instalar_pacotes() {
    if ! tem apt-get; then
        aviso "Distribuição sem apt. Instale os equivalentes de: ${OBRIGATORIOS[*]} ${OPCIONAIS[*]}"
        return 0
    fi
    [ "$(id -u)" -eq 0 ] || tem sudo || falhar "É preciso ser root ou ter sudo para instalar pacotes."
    tentar 2 como_root apt-get update ||
        aviso "apt-get update falhou; usando as listas de pacotes já baixadas."

    local falta opcional
    mapfile -t falta < <(faltando "${OBRIGATORIOS[@]}")
    if [ "${#falta[@]}" -gt 0 ]; then
        info "Instalando: ${falta[*]}"
        if ! tentar 2 como_root env DEBIAN_FRONTEND=noninteractive \
            apt-get install -y --no-install-recommends "${falta[@]}"; then
            # Um único pacote ausente derruba o lote inteiro: tenta um a um.
            for opcional in "${falta[@]}"; do
                como_root env DEBIAN_FRONTEND=noninteractive \
                    apt-get install -y --no-install-recommends "$opcional" ||
                    aviso "Pacote obrigatório não instalado: $opcional"
            done
        fi
    else
        info "Pacotes obrigatórios já instalados."
    fi
    mapfile -t falta < <(faltando "${OPCIONAIS[@]}")
    for opcional in "${falta[@]}"; do
        como_root env DEBIAN_FRONTEND=noninteractive \
            apt-get install -y --no-install-recommends "$opcional" ||
            aviso "Pacote opcional não instalado: $opcional"
    done
}

instalar_rust() {
    carregar_cargo
    if tem cargo && tem rustup; then
        info "Rust já instalado: $(cargo --version)"
        # rust-toolchain.toml pede o canal stable; dentro do repositório o rustup o respeita.
        (cd "$RAIZ" && tentar 2 rustup toolchain install stable --profile minimal \
            -c rustfmt -c clippy) || aviso "Não foi possível atualizar o Rust; usando o atual."
        return 0
    fi
    if tem cargo; then
        aviso "Rust instalado sem rustup; precisa ser um stable recente. Versão: $(cargo --version)"
        return 0
    fi
    local arq sha tmp
    arq=$(uname -m)
    case "$arq" in
    x86_64) sha=$RUSTUP_SHA256_x86_64 ;;
    aarch64) sha=$RUSTUP_SHA256_aarch64 ;;
    *)
        aviso "Sem instalador do Rust para $arq; instale por https://rustup.rs"
        return 0
        ;;
    esac
    tmp=$(mktemp -d) || return 1
    if tentar 3 curl -fsSL -o "$tmp/rustup-init" \
        "https://static.rust-lang.org/rustup/archive/$RUSTUP_VERSAO/$arq-unknown-linux-gnu/rustup-init" &&
        echo "$sha  $tmp/rustup-init" | sha256sum -c - && chmod +x "$tmp/rustup-init" &&
        "$tmp/rustup-init" -y --profile minimal -c rustfmt -c clippy; then
        carregar_cargo
        info "Rust instalado. Abra um novo terminal ou rode: . \"\$HOME/.cargo/env\""
    else
        aviso "O Rust não foi instalado; veja o erro acima ou use https://rustup.rs"
    fi
    rm -rf "$tmp"
}

instalar_dev() {
    local item nome tmp
    # Versões iguais às de .github/workflows/ci.yml e do Makefile, quando fixadas lá.
    for item in cargo-deny typos-cli zizmor@1.32.0 slint-tr-extractor@1.18.1 xtr@0.1.11; do
        nome=${item%@*}
        [ "$nome" = typos-cli ] && nome=typos
        tem "$nome" && continue
        info "Instalando $item (compila do código, pode demorar)"
        cargo install --locked "$item" || aviso "Ferramenta de desenvolvimento não instalada: $item"
    done
    if ! tem actionlint; then
        if [ "$(uname -m)" != x86_64 ]; then
            aviso "actionlint: instale manualmente (https://github.com/rhysd/actionlint)"
            return 0
        fi
        tmp=$(mktemp -d) || return 1
        if tentar 3 curl -fsSL -o "$tmp/a.tar.gz" \
            "https://github.com/rhysd/actionlint/releases/download/v$ACTIONLINT_VERSAO/actionlint_${ACTIONLINT_VERSAO}_linux_amd64.tar.gz" &&
            echo "$ACTIONLINT_SHA256  $tmp/a.tar.gz" | sha256sum -c - &&
            tar -xzf "$tmp/a.tar.gz" -C "$tmp" actionlint; then
            mkdir -p "$HOME/.cargo/bin" && mv "$tmp/actionlint" "$HOME/.cargo/bin/"
        else
            aviso "Ferramenta de desenvolvimento não instalada: actionlint"
        fi
        rm -rf "$tmp"
    fi
}

verificar() {
    local falta=() opc=() f
    if tem apt-get; then
        mapfile -t falta < <(faltando "${OBRIGATORIOS[@]}")
        mapfile -t opc < <(faltando "${OPCIONAIS[@]}")
    else
        aviso "Sem apt: só dá para conferir os comandos, não as bibliotecas."
        if [ "$MODO" = completo ]; then
            for f in cc cmake nasm pkg-config patchelf appstreamcli zsyncmake; do
                tem "$f" || falta+=("$f")
            done
        fi
    fi
    if [ "$MODO" = completo ]; then
        carregar_cargo
        if tem cargo; then info "Rust: $(cargo --version)"; else falta+=("rust (rustup)"); fi
    fi
    if [ "$DEV" -eq 1 ]; then
        for f in cargo-deny typos zizmor slint-tr-extractor xtr actionlint; do
            tem "$f" || falta+=("$f")
        done
    fi
    [ "${#opc[@]}" -eq 0 ] || aviso "Opcionais ausentes: ${opc[*]}"
    if [ "${#falta[@]}" -gt 0 ]; then
        erro "Obrigatórios ausentes: ${falta[*]}"
        return 1
    fi
    info "Ambiente completo."
}

iniciar_log instalar-ambiente
if [ "$VERIFICAR" -eq 0 ]; then
    instalar_pacotes
    [ "$MODO" = completo ] && instalar_rust
    if [ "$DEV" -eq 1 ]; then
        if tem cargo; then instalar_dev; else aviso "--dev precisa do Rust; ignorado."; fi
    fi
    info "Conferindo o resultado"
fi
verificar
codigo=$?
resumo_avisos
if [ "$codigo" -eq 0 ] && [ "$MODO" = completo ]; then
    info "Próximo passo: scripts/compilar.sh"
    tem gh && ! gh auth status >/dev/null 2>&1 &&
        info "Para publicar releases, autentique uma vez: gh auth login"
fi
exit "$codigo"
