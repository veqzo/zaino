#!/bin/sh
# Git resolves its index-pack subprocess through GIT_EXEC_PATH.
# Rotate the global options behind the subcommand. Keep each argument intact,
# including the empty filename Git passes for a complete-history transfer.
# Fail closed on a global option this guard does not know: running the real Git
# unguarded would skip the pack input limit.
globals=0
while [ "$#" -gt "$globals" ]; do
    case "$1" in
        --shallow-file|-c|-C|--git-dir|--work-tree|--namespace|--config-env|--attr-source)
            if [ "$(( $# - globals ))" -lt 2 ]; then
                printf 'zaino transfer guard: %s needs a value\n' "$1" >&2
                exit 1
            fi
            set -- "$@" "$1" "$2"
            shift 2
            globals=$((globals + 2))
            ;;
        --exec-path|--html-path|--man-path|--info-path|--version|--help|--bare|\
        --no-replace-objects|--no-lazy-fetch|--no-optional-locks|--no-advice|\
        --no-pager|--paginate|--literal-pathspecs|--glob-pathspecs|\
        --noglob-pathspecs|--icase-pathspecs|-p|-P|-v|-h)
            set -- "$@" "$1"
            shift
            globals=$((globals + 1))
            ;;
        --*=*|-c?*|-C?*)
            set -- "$@" "$1"
            shift
            globals=$((globals + 1))
            ;;
        -*)
            printf 'zaino transfer guard: unknown Git global option: %s\n' "$1" >&2
            exit 1
            ;;
        *) break ;;
    esac
done

case "$1" in
    index-pack) ;;
    zaino-transfer-probe)
        find "$ZAINO_TRANSFER_STATE" -type f -name git -exec sh -c 'od -An -N 2 -tu1 "$1"' sh {} \; > "$ZAINO_TRANSFER_STATE/probe" || exit 1
        awk 'NF == 2 && $1 == 35 && $2 == 33 { found = 1 } END { exit !found }' \
            "$ZAINO_TRANSFER_STATE/probe" || exit 1
        command -v cat dd mkdir rmdir wc >/dev/null || exit 1
        : > "$ZAINO_TRANSFER_STATE/ready"
        exit
        ;;
    # Both commands can write objects without going through the pack indexer.
    http-fetch|unpack-objects) exit 1 ;;
    *)
        remaining_args=$(( $# - globals ))
        while [ "$remaining_args" -gt 0 ]; do
            set -- "$@" "$1"
            shift
            remaining_args=$((remaining_args - 1))
        done
        exec "$ZAINO_TRANSFER_GIT" "$@"
        ;;
esac
shift
index_args=$(( $# - globals ))

refuse() {
    : > "$ZAINO_TRANSFER_STATE/refused"
    exit 1
}

# Serialize indexers and measure the remaining budget before each pack.
mkdir "$ZAINO_TRANSFER_STATE/indexing" || exit 1
trap 'rmdir "$ZAINO_TRANSFER_STATE/indexing"' EXIT
header="$ZAINO_TRANSFER_STATE/header"
count_header() {
    [ "$#" -eq 12 ] || return 1
    [ "$1 $2 $3 $4" = '80 65 67 75' ] || return 1
    printf '%s\n' "$(( $9 * 16777216 + ${10} * 65536 + ${11} * 256 + ${12} ))"
}
pre_read=false
remaining_args=$index_args
for arg do
    [ "$remaining_args" -gt 0 ] || break
    remaining_args=$((remaining_args - 1))
    case "$arg" in
        --pack_header=*)
            objects=${arg#*,}
            case "$objects" in ''|*[!0-9]*) exit 1 ;; esac
            pre_read=true
            ;;
    esac
done
if ! "$pre_read"; then
    dd bs=1 count=12 of="$header" 2>/dev/null || exit 1
    bytes=$(od -An -v -tu1 "$header") || exit 1
    # The whitespace-delimited fields contain only unsigned bytes from od.
    objects=$(count_header $bytes) || exit 1
fi
if [ -d "$ZAINO_TRANSFER_OBJECTS" ]; then
    find "$ZAINO_TRANSFER_OBJECTS" -type f -exec sh -c '
        for file do wc -c < "$file" || exit 1; done
    ' sh {} + > "$ZAINO_TRANSFER_STATE/sizes" || exit 1
    used=$(awk '{ total += $1 } END { printf "%.0f\n", total }' "$ZAINO_TRANSFER_STATE/sizes") || exit 1
else
    used=0
fi
remaining=$((ZAINO_TRANSFER_LIMIT - used))
# A v2 index contains an 8-byte header, a 1024-byte fanout table, two
# hashes, and a hash plus two 32-bit fields per object. At this cap no
# offset needs another 64-bit entry. A transient .keep is at most 1 KiB.
read_object_format() {
    shift "$index_args"
    "$ZAINO_TRANSFER_GIT" "$@" config --local --get extensions.objectFormat
}
if object_format=$(read_object_format "$@"); then
    :
else
    [ "$?" -eq 1 ] || exit 1
    object_format=sha1
fi
case "$object_format" in
    sha256) hash=32 ;;
    sha1|'') hash=20 ;;
    *) exit 1 ;;
esac
available=$((remaining - 1032 - 2 * hash - objects * (hash + 8)))
[ "$available" -ge "$((12 + hash))" ] || refuse

# Never permit index-pack to append bases from the existing cache. Git's noop
# negotiator makes the upstream send a self-contained pack on a normal fetch.
set -- "$@" -c pack.indexVersion=2 -c pack.writeReverseIndex=false \
    index-pack "--max-input-size=$available"
while [ "$index_args" -gt 0 ]; do
    arg=$1
    shift
    index_args=$((index_args - 1))
    case "$arg" in
        --fix-thin) ;;
        *) set -- "$@" "$arg" ;;
    esac
done

: > "$ZAINO_TRANSFER_STATE/limited" || exit 1
if "$pre_read"; then
    "$ZAINO_TRANSFER_GIT" "$@"
else
    { cat "$header"; cat; } | "$ZAINO_TRANSFER_GIT" "$@"
fi
