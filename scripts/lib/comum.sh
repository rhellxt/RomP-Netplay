# shellcheck shell=bash
# Funções comuns aos scripts do RomP Netplay: log em tela + arquivo, novas tentativas e versão.
# Uso: source "$(dirname "${BASH_SOURCE[0]}")/lib/comum.sh"

RAIZ="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
export RAIZ
AVISOS=()

# iniciar_log <nome>: duplica toda a saída em logs/<nome>-<data>.log. Sem permissão de escrita,
# avisa e continua só na tela.
iniciar_log() {
    ARQUIVO_LOG=""
    local alvo
    alvo="$RAIZ/logs/$1-$(date +%Y%m%d-%H%M%S).log"
    if mkdir -p "$RAIZ/logs" 2>/dev/null && : >"$alvo" 2>/dev/null; then
        ARQUIVO_LOG="$alvo"
        exec > >(tee -a "$ARQUIVO_LOG") 2>&1
        info "Log: $ARQUIVO_LOG"
    else
        aviso "Não foi possível gravar em $RAIZ/logs; seguindo só com a saída na tela."
    fi
}

_linha() { printf '%s [%s] %s\n' "$(date +%H:%M:%S)" "$1" "$2"; }
info() { _linha INFO "$*"; }
aviso() {
    AVISOS+=("$*")
    _linha AVISO "$*"
}
erro() { _linha ERRO "$*"; }
falhar() {
    erro "$*"
    [ -n "${ARQUIVO_LOG:-}" ] && erro "Detalhes em $ARQUIVO_LOG"
    exit 1
}

tem() { command -v "$1" >/dev/null 2>&1; }

# tentar <vezes> <comando...>: repete com espera crescente (falhas de rede).
tentar() {
    local vezes=$1 n=1
    shift
    until "$@"; do
        if [ "$n" -ge "$vezes" ]; then
            erro "Falhou após $vezes tentativa(s): $*"
            return 1
        fi
        _linha AVISO "Tentativa $n/$vezes falhou: $*. Repetindo em $((n * 3))s."
        sleep $((n * 3))
        n=$((n + 1))
    done
}

versao_cargo() { sed -n 's/^version = "\(.*\)"/\1/p' "$RAIZ/Cargo.toml" | head -n 1; }
versao_netplay() {
    sed -n 's/^pub const NETPLAY_VERSION: &str = "\(.*\)";/\1/p' \
        "$RAIZ/crates/romp-netplay/src/lib.rs" | head -n 1
}
# A mesma conta que release.yml faz: <Cargo.toml>-<NETPLAY_VERSION>.
versao_completa() {
    local cargo netplay
    cargo=$(versao_cargo)
    netplay=$(versao_netplay)
    [ -n "$cargo" ] || return 1
    printf '%s%s\n' "$cargo" "${netplay:+-$netplay}"
}

# O cargo recém-instalado ainda não está no PATH do shell atual.
carregar_cargo() {
    if ! tem cargo && [ -d "$HOME/.cargo/bin" ]; then
        export PATH="$HOME/.cargo/bin:$PATH"
    fi
}

resumo_avisos() {
    [ "${#AVISOS[@]}" -eq 0 ] && return 0
    echo
    info "Avisos desta execução:"
    printf '  - %s\n' "${AVISOS[@]}"
}
