#!/bin/sh
# Git resolves its index-pack subprocess through GIT_EXEC_PATH.
case "$1" in
    index-pack) ;;
    zaino-transfer-probe)
        command -v awk cat dd find mkdir od rmdir sh wc >/dev/null || exit 1
        : > "$ZAINO_TRANSFER_STATE/ready"
        exit
        ;;
    # A server must not bypass the pack stream with an unsolicited URI.
    http-fetch) exit 1 ;;
    *) exec "$ZAINO_TRANSFER_GIT" "$@" ;;
esac
shift

refuse() {
    : > "$ZAINO_TRANSFER_STATE/refused"
    exit 1
}

# Serialize indexers and measure the remaining budget before each pack.
mkdir "$ZAINO_TRANSFER_STATE/indexing" || exit 1
trap 'rmdir "$ZAINO_TRANSFER_STATE/indexing"' EXIT
header="$ZAINO_TRANSFER_STATE/header"
dd bs=1 count=12 of="$header" 2>/dev/null || exit 1
bytes=$(od -An -v -tu1 "$header") || exit 1
# The whitespace-delimited fields contain only unsigned bytes from od.
count() {
    [ "$#" -eq 12 ] || return 1
    [ "$1 $2 $3 $4" = '80 65 67 75' ] || return 1
    printf '%s\n' "$(( $9 * 16777216 + ${10} * 65536 + ${11} * 256 + ${12} ))"
}
objects=$(count $bytes) || exit 1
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
if object_format=$("$ZAINO_TRANSFER_GIT" config --local --get extensions.objectFormat); then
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
for arg do
    shift
    case "$arg" in
        --fix-thin) ;;
        *) set -- "$@" "$arg" ;;
    esac
done

{ cat "$header"; cat; } | "$ZAINO_TRANSFER_GIT" -c pack.indexVersion=2 \
    -c pack.writeReverseIndex=false index-pack "--max-input-size=$available" "$@"
