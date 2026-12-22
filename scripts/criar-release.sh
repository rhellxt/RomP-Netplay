#!/usr/bin/env bash
# Cria a release no GitHub: a partir de dist/ (padrão) ou pelo GitHub Actions (--ci).
set -uo pipefail
# shellcheck source=scripts/lib/comum.sh
source "$(dirname "${BASH_SOURCE[0]}")/lib/comum.sh"

ajuda() {
    cat <<'FIM'
Uso: scripts/criar-release.sh [opção...]

  (sem opção)              Publica os pacotes de dist/ gerados por scripts/compilar.sh
  --ci                     Só envia a tag; o GitHub Actions compila (Linux e Windows),
                           testa e publica. Recomendado.
  --simular                Faz as conferências e mostra o que faria, sem alterar nada
  --sim                    Não pede confirmação
  --permitir-glibc-nova    Publica mesmo que os binários não rodem no Ubuntu 22.04
  -h, --help               Esta ajuda

A versão vem de Cargo.toml + NETPLAY_VERSION (crates/romp-netplay/src/lib.rs) e precisa de
uma seção no CHANGELOG.md.
FIM
}

CI=0
SIMULAR=0
SIM=0
GLIBC_NOVA=0
while [ $# -gt 0 ]; do
    case "$1" in
    --ci) CI=1 ;;
    --simular) SIMULAR=1 ;;
    --sim) SIM=1 ;;
    --permitir-glibc-nova) GLIBC_NOVA=1 ;;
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

iniciar_log criar-release
cd "$RAIZ" || falhar "Não foi possível entrar em $RAIZ"
NOTAS=$(mktemp) || falhar "Não foi possível criar um arquivo temporário"
trap 'rm -f "$NOTAS"' EXIT

# Junta todos os problemas antes de parar, para corrigir de uma vez.
PROBLEMAS=0
problema() {
    erro "$*"
    PROBLEMAS=$((PROBLEMAS + 1))
}

VERSAO=$(versao_completa) || falhar "Não foi possível ler a versão em Cargo.toml"
TAG="v$VERSAO"
COMMIT=$(git rev-parse HEAD) || falhar "Isto não é um repositório git"
info "Release $TAG a partir de $COMMIT"

[ -z "$(git status --porcelain)" ] || problema "Há alterações sem commit."
tentar 3 git fetch --quiet origin main || problema "Não foi possível consultar o GitHub (git fetch)."
git merge-base --is-ancestor HEAD origin/main 2>/dev/null ||
    problema "Este commit ainda não está em origin/main; faça push antes."
make -s release-notes VERSION="$VERSAO" >"$NOTAS" ||
    problema "CHANGELOG.md não tem a seção [$VERSAO]."

# ^{} mostra o commit de uma tag anotada; numa tag simples só existe a primeira linha.
TAG_REMOTA=""
if refs=$(tentar 3 git ls-remote origin "refs/tags/$TAG" "refs/tags/$TAG^{}"); then
    TAG_REMOTA=$(awk 'END { print $1 }' <<<"$refs")
else
    problema "Não foi possível consultar as tags do GitHub."
fi
if [ -n "$TAG_REMOTA" ] && [ "$TAG_REMOTA" != "$COMMIT" ]; then
    problema "A tag $TAG já existe em outro commit ($TAG_REMOTA). Aumente NETPLAY_VERSION."
fi

ARQUIVOS=()
if [ "$CI" -eq 1 ]; then
    [ "$TAG_REMOTA" != "$COMMIT" ] ||
        problema "A tag $TAG já foi enviada. Repita o workflow Release em Actions, se ele falhou."
else
    if ! tem gh; then
        problema "Falta o GitHub CLI (gh): scripts/instalar-ambiente.sh"
    elif ! gh auth status >/dev/null 2>&1; then
        problema "GitHub CLI sem login: gh auth login"
    fi
    if [ -f dist/COMPILACAO.txt ]; then
        if ! grep -qx "versao=$VERSAO" dist/COMPILACAO.txt ||
            ! grep -qx "commit=$COMMIT" dist/COMPILACAO.txt; then
            problema "dist/ é de outra versão ou commit; rode scripts/compilar.sh de novo."
        fi
        if ! grep -qx "glibc=ok" dist/COMPILACAO.txt && [ "$GLIBC_NOVA" -eq 0 ]; then
            problema "Os binários não rodam no Ubuntu 22.04. Use --ci ou --permitir-glibc-nova."
        fi
    else
        problema "dist/ não tem uma compilação completa; rode scripts/compilar.sh"
    fi
    shopt -s nullglob
    for f in dist/RomP-"$VERSAO"-*; do [ -f "$f" ] && ARQUIVOS+=("$f"); done
    if [ "${#ARQUIVOS[@]}" -eq 0 ]; then
        problema "Nenhum pacote da versão $VERSAO em dist/"
    else
        for f in dist/RomP-"$VERSAO"-*.sha512; do
            (cd dist && sha512sum --quiet -c "$(basename "$f")") || problema "Soma inválida: $f"
        done
    fi
fi

if [ "$PROBLEMAS" -gt 0 ]; then
    [ "$SIMULAR" -eq 1 ] && falhar "Simulação: $PROBLEMAS problema(s) impediriam a release."
    falhar "$PROBLEMAS problema(s); nada foi publicado."
fi

if [ "$CI" -eq 1 ]; then
    info "Será enviada a tag $TAG; o workflow Release compila e publica."
else
    info "Será criada a pré-release $TAG com:"
    printf '  %s\n' "${ARQUIVOS[@]}"
fi
echo "--- Notas ---"
cat "$NOTAS"
echo "-------------"
if [ "$SIMULAR" -eq 1 ]; then
    info "Simulação concluída; nada foi alterado."
    exit 0
fi
if [ "$SIM" -eq 0 ]; then
    [ -t 0 ] || falhar "Sem terminal para confirmar; use --sim."
    read -r -p "Publicar $TAG no GitHub? [s/N] " resposta
    [[ "$resposta" =~ ^[sS]$ ]] || falhar "Cancelado; nada foi publicado."
fi

REPO=$(git remote get-url origin | sed -E 's#^(git@|ssh://git@|https://)github\.com[:/]##; s#\.git$##')
if [ "$CI" -eq 1 ]; then
    if ! git rev-parse -q --verify "refs/tags/$TAG" >/dev/null; then
        git tag "$TAG" "$COMMIT" || falhar "Não foi possível criar a tag."
    fi
    [ "$(git rev-parse "$TAG^{commit}")" = "$COMMIT" ] ||
        falhar "A tag local $TAG aponta para outro commit."
    tentar 3 git push origin "refs/tags/$TAG" || falhar "A tag não foi enviada."
    info "Acompanhe: https://github.com/$REPO/actions/workflows/release.yml"
    exit 0
fi

# Criar a release também cria a tag, o que dispara o workflow Release. Ele encontra a release
# pronta e acrescenta os pacotes feitos no CI (inclusive o do Windows).
if gh release view "$TAG" --repo "$REPO" >/dev/null 2>&1; then
    info "A release já existe; atualizando os arquivos."
else
    gh release create "$TAG" --repo "$REPO" --target "$COMMIT" --prerelease \
        --title "RomP Netplay $VERSAO (Prototype)" --notes-file "$NOTAS" ||
        falhar "A release não foi criada."
fi
tentar 3 gh release upload "$TAG" "${ARQUIVOS[@]}" --repo "$REPO" --clobber ||
    falhar "Upload incompleto. Rode o script de novo para continuar."
info "Publicada: https://github.com/$REPO/releases/tag/$TAG"
