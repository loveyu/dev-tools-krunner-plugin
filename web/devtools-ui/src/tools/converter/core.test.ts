import { describe, expect, it, vi } from 'vitest';

import { WEB_CODECS } from './codecs';
import { convertText } from './core';
import { detectFormat } from './detect';
import { FORMAT_DEFINITIONS } from './formats';
import type { FormatId, NativeExecutor, WebCodec } from './types';

const unexpectedNativeCall: NativeExecutor = (): Promise<string> =>
  Promise.reject(new Error('不应调用 native 转换器'));

describe('convertText', () => {
  it('在纯 Web 转换器之间保留结构和值类型', async () => {
    const output = await convertText(
      '{"zero":0,"disabled":false,"nested":"{\\"ok\\":true}"}',
      'json-deep',
      'yaml',
      unexpectedNativeCall,
    );

    expect(output).toContain('zero: 0');
    expect(output).toContain('disabled: false');
    expect(output).toContain('ok: true');
  });

  it('通过异步 native 边界解析和输出 PHP 格式', async () => {
    const native = vi.fn<NativeExecutor>((request) => {
      if (request.direction === 'parse') return Promise.resolve('{"name":"devtools"}');
      return Promise.resolve(`serialized:${request.payload}`);
    });

    const output = await convertText('a:1:{...}', 'php-serialize', 'php-array', native);

    expect(output).toBe('serialized:{"name":"devtools"}');
    expect(native).toHaveBeenNthCalledWith(1, {
      direction: 'parse',
      format: 'php-serialize',
      payload: 'a:1:{...}',
    });
    expect(native).toHaveBeenNthCalledWith(2, {
      direction: 'stringify',
      format: 'php-array',
      payload: '{"name":"devtools"}',
    });
  });

  it('拒绝把仅输出和仅输入格式放错方向', async () => {
    await expect(convertText('{}', 'json-min', 'json', unexpectedNativeCall)).rejects.toThrow(
      'convert.errors.sourceFormatNotParsable',
    );
    await expect(convertText('{}', 'json', 'toml', unexpectedNativeCall)).rejects.toThrow(
      'convert.errors.targetFormatNotStringifiable',
    );
  });
});

describe('Web codecs', () => {
  it('支持 JSON5、XML、CSV、Query 与 Cookie 的主链路', () => {
    expect(parse('js-object', "{name: 'devtools', enabled: true}")).toEqual({
      name: 'devtools',
      enabled: true,
    });
    expect(parse('xml', '<root enabled="true"><name>devtools</name></root>')).toEqual({
      root: { '@_enabled': true, name: 'devtools' },
    });
    expect(parse('csv', 'name,enabled\ndevtools,true')).toEqual([
      { name: 'devtools', enabled: 'true' },
    ]);
    expect(parse('query-rfc3986', 'name=devtools&tag%5B0%5D=kde')).toEqual({
      name: 'devtools',
      tag: ['kde'],
    });
    expect(parse('cookie', 'name=devtools; desktop=KDE')).toEqual({
      name: 'devtools',
      desktop: 'KDE',
    });
  });

  it('支持 Postman、行文本、URI 和 JWT', () => {
    expect(parse('postman-bulk', 'name:devtools\nnote:hello↵world')).toEqual({
      name: 'devtools',
      note: 'hello\nworld',
    });
    expect(parse('line', 'one\r\ntwo')).toEqual(['one', 'two']);
    expect(parse('uri', 'https://u:p@example.com:8443/a?x=1#part')).toMatchObject({
      scheme: 'https',
      host: 'example.com',
      port: 8443,
      user: 'u',
      pass: 'p',
      path: '/a',
      fragment: 'part',
    });
    expect(parse('jwt', 'eyJhbGciOiJub25lIn0.eyJzdWIiOiIxIn0.signature')).toMatchObject({
      headers: { alg: 'none' },
      claims: { sub: '1' },
      signature: 'signature',
    });
  });

  it('支持 UTF-8 Base64、Gzip 和 URL Encode 往返', () => {
    for (const format of ['base64', 'base64-gzip', 'url-encode'] as const) {
      const encoded = stringify(format, '你好 DevTools');
      expect(parse(format, encoded)).toBe('你好 DevTools');
    }
  });

  it('同名 INI section 再次出现时合并且不丢内容', () => {
    const merged = parse(
      'ini',
      ['[owner]', 'name=devtools', 'stage=first', '[owner]', 'stage=second', 'extra=1'].join('\n'),
    ) as Record<string, unknown>;

    expect(merged['owner']).toEqual({ name: 'devtools', stage: 'second', extra: 1 });
  });

  it('XML 开启标准实体往返且缩进不污染 #text', () => {
    const xml = '<root>\n  <msg>a &amp; b &lt; c</msg>\n</root>';
    const parsed = parse('xml', xml) as Record<string, unknown>;
    expect(parsed).toEqual({ root: { msg: 'a & b < c' } });
    const serialized = codec('xml').stringify?.(parsed as never) ?? '';
    expect(serialized).toContain('&amp;');
    expect(serialized).toContain('&lt;');
    expect(parse('xml', serialized)).toEqual({ root: { msg: 'a & b < c' } });
  });

  it('json-deep 不把 64 位长整数字符串强转 Number 丢精度', () => {
    const parsed = parse(
      'json-deep',
      '{"orderId":"7358291047291047291","flag":"true","nested":"{\\"ok\\":1}"}',
    );
    expect(parsed).toEqual({
      orderId: '7358291047291047291',
      flag: 'true',
      nested: { ok: 1 },
    });
  });

  it('RFC3986 Query 保留加号与问号前缀，Cookie 容忍字面 %，非法 Base64+Gzip 返回稳定错误键', () => {
    expect(parse('query-rfc3986', '?expr=a+b&ok=1')).toEqual({ expr: 'a+b', ok: '1' });
    expect(parse('cookie', 'discount=100%; token=abc')).toEqual({
      discount: '100%',
      token: 'abc',
    });
    expect(() => parse('base64-gzip', 'SGVsbG8=')).toThrow('convert.errors.invalidBase64Gzip');
    expect(() => codec('csv').stringify?.([1, 2, 3])).toThrow(
      'convert.errors.tableUnsupportedInput',
    );
  });

  it('拒绝 XML DOCTYPE、CSV __proto__ 列头和原型污染键，并容忍边界标量', () => {
    expect(() => parse('xml', '<!DOCTYPE root><root/>')).toThrow(
      'convert.errors.xmlDoctypeForbidden',
    );
    expect(() => parse('json', '{"__proto__":{"polluted":true}}')).toThrow(
      'convert.errors.forbiddenObjectKey',
    );
    expect(() => parse('csv', '__proto__,name\n1,a')).toThrow('convert.errors.forbiddenKey');
    // 超大纯数字不溢出为 Infinity，保持字符串。
    expect(parse('ini', `huge=${'9'.repeat(400)}`)).toEqual({ huge: '9'.repeat(400) });
    // URI 凭据含未编码 `%` 不抛 URIError。
    expect(parse('uri', 'https://user%ZZ:pass%2@example.com/a')).toMatchObject({
      user: 'user%ZZ',
      pass: 'pass%2',
    });
    // 非对象 JWT header/payload 必须拒绝。
    expect(() => parse('jwt', 'MQ.Mg.')).toThrow('convert.errors.jwtSegments');
  });
});

describe('detectFormat', () => {
  const available = new Set(
    FORMAT_DEFINITIONS.filter((definition) => definition.canParse).map(
      (definition) => definition.id,
    ),
  );

  it.each<[string, FormatId]>([
    ['{"name":"devtools"}', 'json-deep'],
    ["{name: 'devtools'}", 'js-object'],
    ['<root><name>devtools</name></root>', 'xml'],
    ['https://example.com/a?x=1', 'uri'],
    ['a:1:{s:1:"a";i:1;}', 'php-serialize'],
    ['H4sIAAAAAAAAA8tIzcnJVyjPL8pJAQCFEUoNCwAAAA==', 'base64-gzip'],
    ['name=devtools&desktop=kde', 'query-rfc3986'],
    ['?a=1', 'query-rfc3986'],
    ['a=1', 'cookie'],
    ['a=1; b=2;', 'cookie'],
    ['token=abc123', 'cookie'],
    ['name,desktop\ndevtools,kde', 'csv'],
    ['name\tdesktop\ndevtools\tkde', 'tsv'],
    ['name:devtools\ndesktop:kde', 'postman-bulk'],
    ['filter:status=active\nnote:hello↵world', 'postman-bulk'],
    ['[owner]\nname = "devtools"', 'toml'],
    ['ports = [8000, 8001]\nhosts = ["a", "b"]', 'toml'],
    ['[owner]\nname=devtools', 'ini'],
    ['name: devtools', 'yaml'],
    ['a: 1\nb: 2', 'yaml'],
    ['name: devtools\nversion: 1.0', 'yaml'],
    ['user:\n  name: loveyu\n  age: 30', 'yaml'],
    ['name: demo\nnested:\n  child: 1\ntags:\n  [x, y]', 'yaml'],
    ['SGVsbG8=', 'base64'],
    ['aGVsbG8gdw==', 'base64'],
    ['hello%20world', 'url-encode'],
    ['ordinary text', 'plain'],
  ])('把 %s 探测为 %s', (text, expected) => {
    expect(detectFormat(text, available)).toBe(expected);
  });

  it('不会返回当前运行环境不可用的 PHP 来源', () => {
    const webOnly = new Set([...available].filter((format) => format !== 'php-serialize'));
    expect(detectFormat('a:1:{s:1:"a";i:1;}', webOnly)).toBe('plain');
  });
});

function codec(format: FormatId): WebCodec {
  const value = WEB_CODECS[format];
  if (value === undefined) throw new Error(`测试格式没有 codec：${format}`);
  return value;
}

function parse(format: FormatId, text: string): unknown {
  const parser = codec(format).parse;
  if (parser === undefined) throw new Error(`测试格式不支持解析：${format}`);
  return parser(text);
}

function stringify(format: FormatId, value: string): string {
  const generator = codec(format).stringify;
  if (generator === undefined) throw new Error(`测试格式不支持输出：${format}`);
  return generator(value);
}
