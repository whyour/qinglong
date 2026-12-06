import type { Request } from 'express';
import type { Params } from 'express-jwt';
import jwt from 'jsonwebtoken';
import { jwtVerificationKey } from './jwtKey';

type Proof = {
  token: string;
  secret: string;
  exp?: number;
  nbf?: number;
  verified: boolean;
};

// Only the successful cryptographic middleware can promote an entry. Consume
// it once in the same request; neither req.auth nor caller-supplied claims count.
const proofs = new WeakMap<Request, Proof>();

export function requestJwtOptions(secret: string): Params {
  const key = jwtVerificationKey(secret);
  return {
    algorithms: ['HS384'],
    secret(req, decoded) {
      // express-jwt calls this synchronously after reading the Bearer header,
      // before its first verification await. Capture the actual input here:
      // reading the header after verification could bind proof to a changed token.
      const header = req.headers.authorization;
      const claims = decoded?.payload;
      if (typeof header === 'string' && claims && typeof claims === 'object') {
        proofs.set(req, {
          token: header.split(' ')[1],
          secret,
          exp: claims.exp,
          nbf: claims.nbf,
          verified: false,
        });
      }
      // The installed jsonwebtoken v8 types omit the supported KeyObject input.
      return key as jwt.Secret;
    },
    isRevoked(req) {
      // express-jwt invokes this only after successful verification. There is
      // no onExpired override. Live session revocation is still checked later.
      const proof = proofs.get(req);
      if (proof) proof.verified = true;
      return false;
    },
  };
}

export function hasValidJwt(
  token: string,
  secret: string,
  request?: Request,
): boolean {
  const proof = request && proofs.get(request);
  if (request) proofs.delete(request);
  if (proof?.verified && proof.token === token && proof.secret === secret) {
    // Match jsonwebtoken's current-second checks even if expiration, nbf or
    // the wall clock changed while fresh session state was being loaded.
    const now = Math.floor(Date.now() / 1000);
    return (
      typeof proof.exp === 'number' &&
      now < proof.exp &&
      (proof.nbf === undefined || now >= proof.nbf)
    );
  }
  const claims = jwt.verify(token, jwtVerificationKey(secret) as jwt.Secret, {
    algorithms: ['HS384'],
  });
  return typeof claims !== 'string' && typeof claims.exp === 'number';
}
