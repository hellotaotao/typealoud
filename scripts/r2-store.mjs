// Writes to the Cloudflare R2 bucket behind https://models.typealoud.app, TypeAloud's own copy of
// installers, models and engine archives. R2 speaks the S3 API, so requests carry an AWS
// Signature Version 4, computed here to keep the repository free of a JS dependency.
//
// Needs R2_ACCOUNT_ID, R2_ACCESS_KEY_ID and R2_SECRET_ACCESS_KEY. The key pair comes from an R2 API
// token limited to this bucket (RELEASING.md, "Distribution").

import { createHash, createHmac } from "node:crypto";
import { createReadStream, openAsBlob } from "node:fs";
import { pipeline } from "node:stream/promises";

export const R2_PUBLIC_BASE = "https://models.typealoud.app";
export const R2_ENV = ["R2_ACCOUNT_ID", "R2_ACCESS_KEY_ID", "R2_SECRET_ACCESS_KEY"];

const BUCKET = "typealoud-models";
const EMPTY_SHA256 = createHash("sha256").digest("hex");
const TRIES = 3;

const hmac = (key, text) => createHmac("sha256", key).update(text).digest();

export async function sha256File(file) {
  const hash = createHash("sha256");
  await pipeline(createReadStream(file), hash);
  return hash.digest("hex");
}

// The Authorization header for a request without a query string. `headers` must hold every signed
// header, x-amz-date and x-amz-content-sha256 included; the host is added from the URL.
export function authorization({ method, url, headers, region, accessKeyId, secretAccessKey }) {
  const { host, pathname } = new URL(url);
  const signed = Object.entries({ ...headers, host })
    .map(([name, value]) => [name.toLowerCase(), String(value).trim()])
    .sort(([a], [b]) => (a < b ? -1 : 1));
  const names = signed.map(([name]) => name).join(";");
  const time = headers["x-amz-date"];
  const day = time.slice(0, 8);
  const scope = `${day}/${region}/s3/aws4_request`;
  const request = [
    method,
    pathname,
    "",
    ...signed.map(([name, value]) => `${name}:${value}`),
    "",
    names,
    headers["x-amz-content-sha256"],
  ].join("\n");
  const text = ["AWS4-HMAC-SHA256", time, scope, createHash("sha256").update(request).digest("hex")].join("\n");
  const key = [day, region, "s3", "aws4_request"].reduce(hmac, `AWS4${secretAccessKey}`);
  const signature = createHmac("sha256", key).update(text).digest("hex");
  return `AWS4-HMAC-SHA256 Credential=${accessKeyId}/${scope},SignedHeaders=${names},Signature=${signature}`;
}

export function createR2Store(env, { endpoint, retryDelayMs = 2000 } = {}) {
  const missing = R2_ENV.filter((name) => !env[name]);
  if (missing.length) throw new Error(`missing ${missing.join(", ")}`);
  const base = `${endpoint ?? `https://${env.R2_ACCOUNT_ID}.r2.cloudflarestorage.com`}/${BUCKET}`;

  async function send(method, key, headers, body) {
    const url = `${base}/${key}`;
    for (let attempt = 1; ; attempt += 1) {
      const signedHeaders = { ...headers, "x-amz-date": new Date().toISOString().replace(/[-:]|\.\d+/g, "") };
      const auth = authorization({
        method,
        url,
        headers: signedHeaders,
        region: "auto",
        accessKeyId: env.R2_ACCESS_KEY_ID,
        secretAccessKey: env.R2_SECRET_ACCESS_KEY,
      });
      let failure;
      let final = false;
      try {
        const response = await fetch(url, { method, headers: { ...signedHeaders, authorization: auth }, body });
        if (response.ok) return;
        failure = `HTTP ${response.status} ${(await response.text()).slice(0, 300)}`;
        final = response.status < 500 && response.status !== 429;
      } catch (error) {
        failure = error.cause?.message ?? error.message;
      }
      if (final || attempt === TRIES) throw new Error(`${method} ${key}: ${failure}`);
      await new Promise((resolve) => setTimeout(resolve, retryDelayMs * attempt));
    }
  }

  return {
    // R2 checks the body against the signed sha256, so a damaged upload is refused.
    async put(file, key, cacheControl) {
      await send("PUT", key, {
        "cache-control": cacheControl,
        "content-type": key.endsWith(".json") ? "application/json" : "application/octet-stream",
        "x-amz-content-sha256": await sha256File(file),
      }, await openAsBlob(file));
    },
    async remove(key) {
      await send("DELETE", key, { "x-amz-content-sha256": EMPTY_SHA256 });
    },
  };
}
