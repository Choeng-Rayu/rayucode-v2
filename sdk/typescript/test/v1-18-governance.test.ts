import { describe, it } from "node:test";
import assert from "node:assert/strict";
import {
  API_VERSION_MAJOR,
  API_VERSION_MINOR,
  MODEL_ACCESS_GOVERNANCE_CAPABILITY,
  MODEL_ROUTE_PRESENTATION_CAPABILITY,
  type ApiEvent,
  type ModelRouteInfo,
} from "../dist/index.js";

describe("v1.18 model access governance contract", () => {
  it("keeps the v1.18 capability after newer API minor releases", () => {
    assert.equal(API_VERSION_MAJOR, 1);
    assert.ok(API_VERSION_MINOR >= 18);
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
    assert.equal(route.access?.requires_policy, true);
    assert.equal(ev.ev, "error");
    assert.equal(ev.detail_code, "model_access_request_required");
  });
});

describe("v1.19 model picker presentation contract", () => {
  it("exposes display metadata alongside the original model identity", () => {
    assert.equal(API_VERSION_MINOR, 19);
    assert.equal(MODEL_ROUTE_PRESENTATION_CAPABILITY, "model_route_presentation");
    const route: ModelRouteInfo = {
      model: "minimax-m4",
      provider: "Rayu",
      api_method: "rayu",
      available: true,
      detail: "Credits x3 · rayu-hosted · Mini Max M4 · 1M ctx",
      presentation: { label: "Mini Max M4", detail: "Credits x3 · 1M ctx" },
    };
    assert.equal(route.model, "minimax-m4");
    assert.equal(route.presentation?.label, "Mini Max M4");
  });
});
