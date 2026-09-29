// Remove comments/literals and cfg(test) items without hiding later production items.
export function productionSource(source) {
  let clean = '', i = 0;
  while (i < source.length) {
    if (source.startsWith('//', i)) {
      const end = source.indexOf('\n', i); i = end < 0 ? source.length : end;
    } else if (source.startsWith('/*', i)) {
      let depth = 1; i += 2;
      while (i < source.length && depth) {
        if (source.startsWith('/*', i)) { depth++; i += 2; }
        else if (source.startsWith('*/', i)) { depth--; i += 2; }
        else i++;
      }
      clean += ' ';
    } else {
      const raw = source.slice(i).match(/^(?:b?r)(#*)"/);
      if (raw) {
        const end = source.indexOf('"' + raw[1], i + raw[0].length);
        i = end < 0 ? source.length : end + 1 + raw[1].length; clean += ' ';
      } else if (source[i] === '"' || (source[i] === "'" && /^'(?:[^'\\\n]|\\[^\n])'/.test(source.slice(i)))) {
        const quote = source[i++];
        while (i < source.length) {
          if (source[i] === '\\') i += 2;
          else if (source[i++] === quote) break;
        }
        clean += ' ';
      } else clean += source[i++];
    }
  }
  const marker = /#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]/g;
  let result = '', start = 0, match;
  while ((match = marker.exec(clean))) {
    result += clean.slice(start, match.index);
    let at = marker.lastIndex;
    // Test-only modules can have path/allow attributes before their declaration.
    while (/^\s*#\s*\[/.test(clean.slice(at))) {
      const end = clean.indexOf(']', at); at = end < 0 ? clean.length : end + 1;
    }
    const brace = clean.indexOf('{', at), semi = clean.indexOf(';', at);
    if (semi >= 0 && (brace < 0 || semi < brace)) at = semi + 1;
    else if (brace >= 0) {
      at = brace + 1; let depth = 1;
      while (at < clean.length && depth) {
        if (clean[at] === '{') depth++;
        else if (clean[at] === '}') depth--;
        at++;
      }
    } else at = clean.length;
    start = at; marker.lastIndex = at;
  }
  return result + clean.slice(start);
}
