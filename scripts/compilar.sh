#!/usr/bin/env bash
# Compila o RomP Netplay e gera os pacotes em dist/ (por meio do Makefile).
set -uo pipefail
# shellcheck source=scripts/lib/comum.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/comum.sh"

ajuda() {
    cat <<'FIM'
Uso: scripts/compilar.sh [opção]

  (sem opção)       Binários + AppImage + .deb + .rpm + .tar.gz em dist/
  --so-binarios     Só target/release/romp e romp-runner
  --appimage        Binários + AppImage
  --executar        Compila só os binários e abre o RomP
  -h, --help        Esta ajuda

Códigos de saída: 0 tudo certo; 1 a compilação falhou; 2 compilou, mas faltou algum pacote.
FIM
}

ALVO=dist
EXECUTAR=0
case "${1:-}" in
"") ;;
--so-binarios) ALVO=build ;;
--appimage) ALVO=appimage ;;
--executar)
    ALVO=build
    EXECUTAR=1
    ;;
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

[ "$(uname -s)" = Linux ] || {
    echo "Este script é para Linux. Windows e macOS: veja docs/compilacao-e-release.md." >&2
    exit 1
}

iniciar_log compilar
cd "$RAIZ" || falhar "Não foi possível entrar em $RAIZ"
carregar_cargo
faltam=()
for f in cargo make cmake cc; do tem "$f" || faltam+=("$f"); done
[ "${#faltam[@]}" -eq 0 ] ||
    falhar "Faltam: ${faltam[*]}. Rode scripts/instalar-ambiente.sh"
tem nasm || aviso "Sem nasm: o codificador de vídeo por CPU (OpenH264) fica mais lento."

VERSAO=$(versao_completa) || falhar "Não foi possível ler a versão em Cargo.toml"
COMMIT=$(git rev-parse HEAD 2>/dev/null || echo desconhecido)
[ -z "$(git status --porcelain 2>/dev/null)" ] || COMMIT="$COMMIT-modificado"
info "RomP Netplay $VERSAO (commit $COMMIT)"

# Primeiro só os binários: sem eles não há o que empacotar.
info "Compilando os binários"
make build || falhar "A compilação falhou."
info "Binários: target/release/romp e target/release/romp-runner"

codigo=0
if [ "$ALVO" != build ]; then
    # appimagetool roda sem FUSE, como no CI.
    export APPIMAGE_EXTRACT_AND_RUN=1
    marca=$(mktemp)
    if [ "$ALVO" = dist ]; then make_alvo=dist-linux; else make_alvo=appimage; fi
    # Até os pacotes ficarem prontos, dist/ não corresponde a nenhum commit.
    rm -f dist/COMPILACAO.txt
    # -k: se um pacote falhar, os outros ainda são gerados.
    make -k "$make_alvo" VERSION="v$VERSAO" || aviso "Algum pacote falhou; veja o log."

    arq=$(uname -m)
    esperados=("RomP-$VERSAO-$arq.AppImage")
    [ "$ALVO" = dist ] && esperados+=("RomP-$VERSAO-$arq.deb" "RomP-$VERSAO-$arq.rpm"
        "RomP-$VERSAO-linux-$arq.tar.gz")
    for f in "${esperados[@]}"; do
        # -nt: não confunde com um pacote de uma compilação anterior.
        if [ "dist/$f" -nt "$marca" ] && [ -f "dist/$f.sha512" ]; then
            info "Pronto: dist/$f"
        else
            erro "Não gerado: dist/$f"
            codigo=2
        fi
    done
    rm -f "$marca"

    if make glibc-check; then
        glibc=ok
    else
        glibc=nova
        aviso "Estes binários exigem uma glibc mais nova que a do Ubuntu 22.04: servem para esta máquina, mas não para publicar. Para releases use scripts/criar-release.sh --ci"
    fi
    # criar-release.sh confere estes dados antes de publicar.
    [ "$codigo" -eq 0 ] && [ "$ALVO" = dist ] &&
        printf 'versao=%s\ncommit=%s\nglibc=%s\n' "$VERSAO" "$COMMIT" "$glibc" >dist/COMPILACAO.txt
fi

resumo_avisos
if [ "$EXECUTAR" -eq 1 ]; then
    info "Abrindo o RomP"
    exec target/release/romp
fi
exit "$codigo"
