import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MAJOR,
  API_VERSION_MINOR,
  MODEL_ACCESS_GOVERNANCE_CAPABILITY,
  type ApiEvent,
  type ModelRouteInfo,
} from "../dist/index.js";

describe("v1.18 model access governance contract", () => {
  it("exports API_VERSION_MINOR = 18 and capability constant", () => {
    assert.equal(API_VERSION_MAJOR, 1);
    assert.equal(API_VERSION_MINOR, 18);
    assert.equal(MODEL_ACCESS_GOVERNANCE_CAPABILITY, "model_access_governance");
  });

  it("types ModelRouteInfo.access and ApiEvent error governance fields additively", () => {
    const route: ModelRouteInfo = {
      model: "deepseek-4.1-flash-1017-special",
      provider: "Rayu",
      api_method: "rayu",
      available: false,
      detail: "rayu-hosted",
      access: {
        access_mode: "restricted",
        access_status: "policy_acceptance_required",
        requires_policy: true,
        record_prompts: true,
        policy_version: 1,
        policy_title: "Uncensored Terms",
        request_url: "https://rayucode.com/dashboard/models/request/deepseek-4.1-flash-1017-special",
      },
    };
    const ev: ApiEvent = {
      ev: "error",
      code: "internal",
      message: "You don't have permission to use this model.",
      detail_code: "model_access_request_required",
      model_code: "deepseek-4.1-flash-1017-special",
      request_url: "https://rayucode.com/dashboard/models/request/deepseek-4.1-flash-1017-special",
    };
    assert.equal(route.access?.record_prompts, true);
    assert.equal(ev.ev, "error");
    assert.equal(ev.detail_code, "model_access_request_required");
  });
});
