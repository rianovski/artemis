export function failForSymbols(): never {
  const visual = '🔥';
  throw new Error('SECRET_CANARY_SYMBOL_MESSAGE' + visual);
}
