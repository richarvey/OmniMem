# Read one key from OmniMem's .env syntax without evaluating the file.
# As in omnimem_core::env::parse_settings, the last assignment wins.
function value(text,    quote, out, i, c, following) {
    sub(/^[[:space:]]+/, "", text)
    quote = substr(text, 1, 1)
    if (quote == "\"" || quote == "'") {
        for (i = 2; i <= length(text); i++) {
            c = substr(text, i, 1)
            if (c == quote) return out
            following = substr(text, i + 1, 1)
            if (quote == "\"" && c == "\\" && (following == "\"" || following == "\\")) {
                c = following
                i++
            }
            out = out c
        }
    }
    sub(/(^|[[:space:]])#.*/, "", text)
    sub(/[[:space:]]+$/, "", text)
    return text
}
{
    line = $0
    sub(/^[[:space:]]*/, "", line)
    sub(/^export[[:space:]]+/, "", line)
    at = index(line, "=")
    if (!at) next
    name = substr(line, 1, at - 1)
    sub(/[[:space:]]+$/, "", name)
    if (name == key) found = value(substr(line, at + 1))
}
END { print found }
