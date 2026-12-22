import { SyntaxValidator } from 'fast-xml-validator';
import JSON5 from 'json5';
import { parse as parseToml } from 'smol-toml';
import { parse as parseYaml } from 'yaml';

import { WEB_CODECS } from './codecs';
import type { FormatId } from './types';

export function detectFormat(text: string, availableSources: ReadonlySet<FormatId>): FormatId {
  const value = text.trim();
  if (value === '') return 'plain';

  const candidates: readonly [FormatId, () => boolean][] = [
    ['jwt', (): boolean => isJwt(value)],
    ['json-deep', (): boolean => isJson(value)],
    ['xml', (): boolean => isXml(value)],
    ['uri', (): boolean => isUri(value)],
    ['php-serialize', (): boolean => isPhpSerialize(value)],
    ['js-object', (): boolean => isJsObject(value)],
    ['base64-gzip', (): boolean => isBase64Gzip(value)],
    ['cookie', (): boolean => isCookie(value)],
    ['query-rfc3986', (): boolean => isQuery(value)],
    ['toml', (): boolean => isToml(value)],
    ['tsv', (): boolean => isDelimitedTable(value, '\t')],
    ['csv', (): boolean => isDelimitedTable(value, ',')],
    ['yaml', (): boolean => isYaml(value)],
    ['postman-bulk', (): boolean => isPostmanBulk(value)],
    ['ini', (): boolean => isIni(value)],
    ['base64', (): boolean => isBase64(value)],
    ['url-encode', (): boolean => isUrlEncoded(value)],
  ];

  for (const [format, matches] of candidates) {
    if (availableSources.has(format) && matches()) return format;
  }
  return 'plain';
}

function isJson(text: string): boolean {
  if (!/^[{[]/.test(text)) return false;
  try {
    JSON.parse(text);
    return true;
  } catch {
    return false;
  }
}

function isJwt(text: string): boolean {
  if (!/^[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*$/.test(text)) return false;
  try {
    WEB_CODECS.jwt?.parse?.(text);
    return true;
  } catch {
    return false;
  }
}

function isXml(text: string): boolean {
  if (!text.startsWith('<') || /<!DOCTYPE/i.test(text)) return false;
  try {
    SyntaxValidator.validate(text);
    return true;
  } catch {
    return false;
  }
}

function isUri(text: string): boolean {
  try {
    const url = new URL(text);
    return url.protocol.length > 1 && url.hostname !== '';
  } catch {
    return false;
  }
}

function isPhpSerialize(text: string): boolean {
  // 严格匹配 PHP serialize 语法前缀，避免抢占 `a: 1` / `s: foo` 等常见 YAML 或 Postman Bulk。
  return /^(?:N;|b:[01];|i:-?\d+;|d:-?(?:\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|INF|NAN);|s:\d+:"|a:\d+:\{|O:\d+:")/.test(
    text,
  );
}

function isJsObject(text: string): boolean {
  if (!/^[{[]/.test(text)) return false;
  try {
    JSON5.parse<unknown>(text);
    return true;
  } catch {
    return false;
  }
}

function isBase64Gzip(text: string): boolean {
  const compact = text.replaceAll(/\s/g, '');
  // Gzip 魔数 0x1f 0x8b 非合法 UTF-8，必须直接按二进制 Base64 解码检查而非经由 UTF-8 校验的 isBase64。
  if (compact.length < 8 || compact.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(compact)) {
    return false;
  }
  try {
    const binary = atob(compact);
    return binary.charCodeAt(0) === 0x1f && binary.charCodeAt(1) === 0x8b;
  } catch {
    return false;
  }
}

function looksLikePaddedBase64(text: string): boolean {
  return (
    !text.includes('\n') &&
    text.length >= 8 &&
    text.length % 4 === 0 &&
    /^[A-Za-z0-9+/]+={1,2}$/.test(text)
  );
}

function isCookie(text: string): boolean {
  // 含 & 的多对输入属于 query string，含换行的属于 ini/toml 等多行格式；
  // 排除以 `?` 开头（单对 query）、等号两侧带空格（单行 TOML/INI）以及带 `=`/`==` 填充的整串 Base64。
  if (text.includes('&') || text.includes('\n') || text.startsWith('?')) return false;
  if (looksLikePaddedBase64(text)) {
    return false;
  }
  const pairs = text
    .split(';')
    .map((pair) => pair.trim())
    .filter((pair) => pair !== '');
  if (pairs.length === 0) return false;
  return pairs.every((pair) => /^[^=;\s&]+=\S/.test(pair));
}

function isQuery(text: string): boolean {
  if (text.includes('\n')) return false;
  const hasPrefix = text.startsWith('?');
  const cleaned = hasPrefix ? text.slice(1) : text;
  const pairs = cleaned.split('&');
  // 显式带 `?` 前缀时允许单对查询参数（如 `?a=1`），无前缀时要求至少 2 对避免抢占 Cookie。
  return (
    pairs.length >= (hasPrefix ? 1 : 2) && pairs.every((pair) => /^[^\s=]+=[^\s]*$/u.test(pair))
  );
}

function isDelimitedTable(text: string, delimiter: ',' | '\t'): boolean {
  const lines = text.split(/\r?\n/).filter((line) => line !== '');
  if (lines.length < 2) return false;
  const columns = countDelimitedColumns(lines[0] ?? '', delimiter);
  return columns >= 2 && lines.every((line) => countDelimitedColumns(line, delimiter) === columns);
}

function countDelimitedColumns(line: string, delimiter: ',' | '\t'): number {
  let columns = 1;
  let inQuotes = false;
  for (let index = 0; index < line.length; index += 1) {
    const ch = line[index];
    if (ch === '"') {
      if (inQuotes && line[index + 1] === '"') {
        index += 1;
      } else {
        inQuotes = !inQuotes;
      }
    } else if (!inQuotes && ch === delimiter) {
      columns += 1;
    }
  }
  return columns;
}

function isPostmanBulk(text: string): boolean {
  const lines = text.split(/\r?\n/).filter((line) => line !== '');
  // 排除带前导缩进的嵌套 YAML 块，且至少包含一行 Postman 风格的无空格 `key:val` 或换行符号 `↵`。
  if (lines.length < 2) return false;
  return (
    lines.every((line) => /^[^\s:][^:]*:/u.test(line)) &&
    lines.some((line) => /^[^\s:][^:]*:(?:[^\s]|$)/u.test(line) || line.includes('↵'))
  );
}

function isToml(text: string): boolean {
  if (!/^\s*(?:\[[^\]]+]|[A-Za-z0-9_.-]+\s*=)/m.test(text)) return false;
  if (
    !text.includes('[') &&
    !text.includes(']') &&
    !/=(?:\s*\[|\s*\{|\s*\d{4}-\d{2}-\d{2})/m.test(text)
  )
    return false;
  try {
    parseToml(text);
    return true;
  } catch {
    return false;
  }
}

function isIni(text: string): boolean {
  if (looksLikePaddedBase64(text)) return false;
  if (!/^\s*(?:\[[^\]]+]|[^=\s]+\s*=\s*\S)/m.test(text)) return false;
  try {
    WEB_CODECS.ini?.parse?.(text);
    return true;
  } catch {
    return false;
  }
}

function isYaml(text: string): boolean {
  if (!/^(?:---\s*$|\s*[-\w]+\s*:\s+)/m.test(text)) return false;
  try {
    const value: unknown = parseYaml(text, { maxAliasCount: 100 });
    return typeof value === 'object' && value !== null;
  } catch {
    return false;
  }
}

function isBase64(text: string): boolean {
  const compact = text.replaceAll(/\s/g, '');
  if (compact.length < 8 || compact.length % 4 !== 0 || !/^[A-Za-z0-9+/]*={0,2}$/.test(compact)) {
    return false;
  }
  try {
    WEB_CODECS.base64?.parse?.(compact);
    return true;
  } catch {
    return false;
  }
}

function isUrlEncoded(text: string): boolean {
  if (!/%[0-9A-Fa-f]{2}/.test(text)) return false;
  try {
    return decodeURIComponent(text) !== text;
  } catch {
    return false;
  }
}
