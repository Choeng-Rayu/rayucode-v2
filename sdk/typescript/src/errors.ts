/**
 * The SDK's error type.
 *
 * Lives in its own module because both the client and the launcher raise it,
 * and importing it from the client would make `launch` and `client` circular.
 */

import type { TurnNotice } from "./protocol.js";

export interface HarnessErrorDetails {
  detailCode?: string;
  modelCode?: string;
  requestUrl?: string;
  retryAfterSecs?: number;
  notice?: TurnNotice;
}

/** A failure with a stable `code`, so callers branch on cause not message text. */
export class HarnessError extends Error {
  readonly code: string;
  readonly detailCode?: string;
  readonly modelCode?: string;
  readonly requestUrl?: string;
  readonly retryAfterSecs?: number;
  readonly notice?: TurnNotice;

  constructor(code: string, message: string, details?: HarnessErrorDetails) {
    super(`${code}: ${message}`);
    this.code = code;
    this.name = "HarnessError";
    this.detailCode = details?.detailCode;
    this.modelCode = details?.modelCode;
    this.requestUrl = details?.requestUrl;
    this.retryAfterSecs = details?.retryAfterSecs;
    this.notice = details?.notice;
  }
}
