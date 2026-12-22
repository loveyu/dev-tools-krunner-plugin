import type { RenderOptions } from '@bwip-js/browser';

import type { BarcodeGenerationRequest } from './types';

/** QR Code 默认纠错等级 M 上限为 2331 UTF-8 字节，按字节校验避免多字节中文透出底层英文报错。 */
export const MAX_QRCODE_BYTES = 2300;
export const MAX_LINEAR_BARCODE_LENGTH = 80;

export function buildBarcodeOptions(request: BarcodeGenerationRequest): RenderOptions {
  const text = request.text;
  if (text.trim() === '') throw new Error('ui.enterContentToEncode');
  if (!Number.isInteger(request.scale) || request.scale < 1 || request.scale > 8) {
    throw new Error('ui.scaleMustBeAnIntegerFrom1To8');
  }

  if (request.format === 'qrcode') {
    if (new TextEncoder().encode(text).length > MAX_QRCODE_BYTES) {
      throw new Error('barcode.errors.textTooLong');
    }
  } else if (text.length > MAX_LINEAR_BARCODE_LENGTH) {
    throw new Error('barcode.errors.textTooLong');
  }

  if (request.format === 'ean13') {
    if (!/^\d{12,13}$/u.test(text)) {
      throw new Error('ui.ean13Requires12DigitsOr13DigitsIncludingThe');
    }
    if (text.length === 13 && !isValidEan13CheckDigit(text)) {
      throw new Error('barcode.errors.ean13CheckDigit');
    }
  }

  if (request.format === 'code39' && !/^[0-9A-Z\- .$/+%]+$/u.test(text)) {
    throw new Error('barcode.errors.code39Charset');
  }

  const common: RenderOptions = {
    bcid: request.format,
    text,
    scale: request.scale,
    includetext: request.format !== 'qrcode',
    textxalign: 'center',
    padding: 12,
    backgroundcolor: 'FFFFFF',
  };
  return request.format === 'qrcode' ? common : { ...common, height: 12 };
}

function isValidEan13CheckDigit(digits: string): boolean {
  let sum = 0;
  for (let index = 0; index < 12; index += 1) {
    const digit = digits.charCodeAt(index) - 48;
    sum += index % 2 === 0 ? digit : digit * 3;
  }
  const expected = (10 - (sum % 10)) % 10;
  return expected === digits.charCodeAt(12) - 48;
}
