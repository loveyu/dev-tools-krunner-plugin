import CryptoJS from 'crypto-js';

export type CipherAlgorithm = 'AES' | 'Rabbit' | 'RC4' | 'TripleDES';

export const CIPHER_ALGORITHMS: readonly CipherAlgorithm[] = ['AES', 'TripleDES', 'Rabbit', 'RC4'];

export const IT_TOOLS_PROJECT_URL = 'https://github.com/CorentinTh/it-tools';

export function encryptText(
  algorithm: CipherAlgorithm,
  plaintext: string,
  passphrase: string,
): string {
  validateInputs(plaintext, passphrase);
  return cipherFor(algorithm).encrypt(plaintext, passphrase).toString();
}

export function decryptText(
  algorithm: CipherAlgorithm,
  ciphertext: string,
  passphrase: string,
): string {
  validateInputs(ciphertext, passphrase);
  // 剥离 OpenSSL `-base64` 导出的 64 列换行和空白，兼容多行密文粘贴。
  const normalizedCiphertext = ciphertext.replaceAll(/\s+/gu, '');
  if (!normalizedCiphertext.startsWith('U2FsdGVkX1')) {
    throw new Error('crypto.errors.saltedCiphertextRequired');
  }
  try {
    const plaintext = cipherFor(algorithm)
      .decrypt(normalizedCiphertext, passphrase)
      .toString(CryptoJS.enc.Utf8);
    // validateInputs 已禁止加密空明文；CryptoJS 对错口令常静默返回空串，必须显式报错。
    if (plaintext === '') {
      throw new Error('crypto.errors.decryptFailed');
    }
    return plaintext;
  } catch (error) {
    throw new Error('crypto.errors.decryptFailed', {
      cause: error,
    });
  }
}

export function isLegacyCipher(algorithm: CipherAlgorithm): boolean {
  return algorithm !== 'AES';
}

type Cipher = {
  encrypt(message: string, passphrase: string): CryptoJS.lib.CipherParams;
  decrypt(ciphertext: string, passphrase: string): CryptoJS.lib.WordArray;
};

function cipherFor(algorithm: CipherAlgorithm): Cipher {
  switch (algorithm) {
    case 'AES':
      return CryptoJS.AES;
    case 'TripleDES':
      return CryptoJS.TripleDES;
    case 'Rabbit':
      return CryptoJS.Rabbit;
    case 'RC4':
      return CryptoJS.RC4;
  }
}

function validateInputs(value: string, passphrase: string): void {
  if (value === '') throw new Error('crypto.errors.emptyInput');
  if (passphrase === '') throw new Error('crypto.errors.emptyPassphrase');
}
