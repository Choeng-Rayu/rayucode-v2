import { describe, expect, it } from "vitest";
import { presentModelRoute, modelPickerOptionLabel } from "../src/client/model-presentation.js";

describe("model picker presentation", () => {
  it("uses the engine label and details without changing route identity", () => {
    const route = {
      model: "minimax-m4",
      provider: "Rayu",
      apiMethod: "rayu",
      detail: "Credits x3 · rayu-hosted · Mini Max M4 · 1M ctx",
      presentation: { label: "Mini Max M4", detail: "Credits x3 · 1M ctx" },
    };
    expect(presentModelRoute(route)).toEqual(route.presentation);
    expect(modelPickerOptionLabel("Mini Max M4", route.provider, route.apiMethod)).toBe("Mini Max M4");
    expect(route.model).toBe("minimax-m4");
  });

  it("reads older hosted catalogs and formats unlabeled IDs", () => {
    expect(presentModelRoute({
      model: "minimax-m4",
      provider: "Rayu",
      detail: "Credits x3 · rayu-hosted · Mini Max M4 (Preview) · 1M ctx",
    })).toEqual({ label: "Mini Max M4 (Preview)", detail: "Credits x3 · 1M ctx" });
    expect(presentModelRoute({
      model: "rayu:qwen4-max",
      detail: "Credits x6 · rayu-hosted · 1M ctx",
    })).toEqual({ label: "Qwen4 Max", detail: "Credits x6 · 1M ctx" });
  });

  it("retains access warnings and other provider labels", () => {
    expect(presentModelRoute({
      model: "rayu-code-one",
      provider: "Rayu",
      detail: "rayu-hosted · Rayu Code One (no permission — contact RayuCode team)",
    })).toEqual({
      label: "Rayu Code One",
      detail: "(no permission — contact RayuCode team)",
    });
    expect(modelPickerOptionLabel("Model", "Anthropic", "claude-oauth")).toBe("Model (Anthropic)");
  });
});
