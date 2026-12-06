import { createPublicKey, createSecretKey, KeyObject } from 'crypto';

// Keep only the last configured key, never a token or a verification result.
// jsonwebtoken otherwise attempts PEM parsing on every HS384 verification.
let cached: { secret: string; key: KeyObject } | undefined;

export function jwtVerificationKey(secret: string): string | KeyObject {
  // An empty secret must remain falsy: converting it to a KeyObject would
  // change jsonwebtoken's rejection of a missing verification key.
  if (typeof secret !== 'string' || !secret) return secret;
  if (cached?.secret === secret) return cached.key;

  let key: KeyObject;
  try {
    // Preserve jsonwebtoken's key-type checks, including rejection of a PEM
    // public key supplied to an HS384-only verifier.
    key = createPublicKey(secret);
  } catch {
    key = createSecretKey(Buffer.from(secret));
  }
  cached = { secret, key };
  return key;
}
