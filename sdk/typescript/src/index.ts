/**
 * TypeScript SDK for the RayuCode harness API.
 *
 * ```ts
 * import { RayucodeClient } from "@rayu-dev/rayucode-sdk";
 * const client = await RayucodeClient.connect({ clientName: "my-app/1.0" });
 * const session = await client.createSession(process.cwd());
 * const turn = await client.run(session.session_id, "hello");
 * console.log(turn.text);
 * client.close();
 * ```
 */

export * from "./protocol.js";
export * from "./rayuCredits.js";
export * from "./sockets.js";
export * from "./framing.js";
export { HarnessError } from "./errors.js";
export {
  launchInstance,
  inheritCredentials,
  inheritCredentialsForProduct,
  userRayuHome,
  userAppConfigDir,
} from "./launch.js";
export type { LaunchOptions, LaunchedInstance } from "./launch.js";
export { bundledRayuBinary, platformBinaryPackage } from "./binary.js";
export { RayucodeClient, unixSocketTransport } from "./client.js";
export type { SdkTool, SessionToolsOptions, ToolExecutionContext, ToolResult } from "./tools.js";
export type {
  AssistantTextMessage,
  ConnectOptions,
  CreateSessionOptions,
  FileChangeActionOptions,
  FileContent,
  FileStatus,
  GlobalEventsOptions,
  RunOptions,
  RunStructuredOptions,
  RuntimeInfo,
  SendMessageOptions,
  StructuredTurnResult,
  Transport,
  TurnResult,
} from "./client.js";
export { StructuredOutputError } from "./structured.js";
export type {
  StructuredOutputAttempt,
  StructuredOutputSchema,
  StructuredValidationIssue,
} from "./structured.js";
