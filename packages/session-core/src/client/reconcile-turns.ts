export interface ReconcilableTurnLike {
  id: string;
  userPrompt: string;
  userRefFiles?: string;
  answerMarkdown?: string;
  workedDuration?: string;
  credits?: string;
  creditsExact?: string;
  kvCachePct?: number;
  kvCacheMissReason?: string;
  modelFallbackNotice?: string;
  baseHistoryTurnCount?: number;
  isLive?: boolean;
  steps?: readonly unknown[];
  workGroups?: readonly unknown[];
  toolGroups?: readonly unknown[];
}

export interface ReconcileChatTurnsInput<TTurn extends ReconcilableTurnLike> {
  historyTurns: readonly TTurn[];
  liveTurn: TTurn | null | undefined;
  completedLiveTurns?: readonly TTurn[];
  /**
   * Number of history turns that existed at the moment `liveTurn` was submitted.
   * Ensures we only match/retire against turns created AFTER submission, so a
   * user intentionally sending the exact same prompt twice in a row keeps both turns.
   */
  baseHistoryTurnCount?: number;
}

export interface StaleLiveTurnCheckInput {
  liveTurn: ReconcilableTurnLike | null | undefined;
  sessionStatus?: string | null;
  lastEventAtMs?: number;
  nowMs?: number;
  gracePeriodMs?: number;
}

const ACTIVE_EDITOR_SELECTION_SUFFIX_RE =
  /\s*\[Active Editor Selection:\s*([^\]]+)\]\s*$/i;
const SWARM_USER_MESSAGE_REMINDER_SUFFIX_RE =
  /(?:\r?\n)+[ \t]*Use swarms to get things done in parallel\.\s*$/i;
const IMAGE_ONLY_FALLBACK_PROMPT = "Analyze the attached image(s).";

/**
 * Strips trailing host/engine prompt suffixes (`[Active Editor Selection: path#Lstart-Lend]`
 * and the swarm mode reminder appended by the Rust engine) so persisted history turns
 * render with a clean prompt bubble + clickable `userRefFiles` pill and match
 * optimistic/live turns cleanly during reconciliation.
 */
export function extractActiveEditorSelectionFromPrompt(
  raw?: string | null
): { prompt: string; refFiles?: string } {
  let text = raw ?? "";
  let refFiles: string | undefined;

  // Strip engine swarm reminder and active-editor selection suffixes in any order.
  for (let i = 0; i < 4; i += 1) {
    const swarmMatch = text.match(SWARM_USER_MESSAGE_REMINDER_SUFFIX_RE);
    if (swarmMatch && swarmMatch.index !== undefined) {
      text = text.slice(0, swarmMatch.index).trimEnd();
      continue;
    }

    const match = text.match(ACTIVE_EDITOR_SELECTION_SUFFIX_RE);
    if (match && match.index !== undefined) {
      text = text.slice(0, match.index).trimEnd();
      if (!refFiles) {
        const rawRef = (match[1] ?? "").trim();
        const normalizedRef = rawRef.replace(
          /#L(\d+)(?:-L?(\d+))?$/i,
          (_m, start: string, end?: string) => (end ? `:${start}-${end}` : `:${start}`)
        );
        if (normalizedRef) {
          refFiles = normalizedRef;
        }
      }
      continue;
    }

    break;
  }

  return {
    prompt: text,
    ...(refFiles ? { refFiles } : {}),
  };
}

export function normalizePromptForDedup(prompt?: string | null): string {
  const { prompt: stripped } = extractActiveEditorSelectionFromPrompt(prompt);
  return stripped.trim().replace(/\s+/g, " ");
}

function isImageOnlyOrEmptyPrompt(normalizedPrompt: string): boolean {
  return (
    normalizedPrompt === "" ||
    normalizedPrompt === IMAGE_ONLY_FALLBACK_PROMPT
  );
}

function promptsMatchForDedup(
  historyPromptRaw: string | null | undefined,
  candidatePromptNormalized: string
): boolean {
  const historyPrompt = normalizePromptForDedup(historyPromptRaw);
  if (historyPrompt === candidatePromptNormalized) {
    return true;
  }
  if (
    isImageOnlyOrEmptyPrompt(historyPrompt) &&
    isImageOnlyOrEmptyPrompt(candidatePromptNormalized)
  ) {
    return true;
  }
  return false;
}

function normalizeAnswerForDedup(answer?: string | null): string {
  return (answer ?? "").trim().replace(/\s+/g, " ");
}

function answersMatchForDedup(
  a?: string | null,
  b?: string | null
): boolean {
  const na = normalizeAnswerForDedup(a);
  const nb = normalizeAnswerForDedup(b);
  if (!na && !nb) return true;
  if (!na || !nb) return false;
  if (na === nb) return true;
  const minLen = Math.min(na.length, nb.length);
  if (minLen >= 16) {
    return (
      na.startsWith(nb) ||
      nb.startsWith(na) ||
      na.includes(nb) ||
      nb.includes(na)
    );
  }
  return false;
}

function hasAssistantContent(turn: ReconcilableTurnLike): boolean {
  if (turn.answerMarkdown && turn.answerMarkdown.trim().length > 0) {
    return true;
  }
  if (Array.isArray(turn.steps) && turn.steps.length > 0) {
    return true;
  }
  if (Array.isArray(turn.workGroups) && turn.workGroups.length > 0) {
    return true;
  }
  if (Array.isArray(turn.toolGroups) && turn.toolGroups.length > 0) {
    return true;
  }
  return false;
}

interface MatchHistoryOptions {
  baseHistoryTurnCount?: number;
  minHistoryIndex?: number;
  claimedIndices?: ReadonlySet<number>;
}

function findMatchingHistoryIndex<TTurn extends ReconcilableTurnLike>(
  historyTurns: readonly TTurn[],
  candidate: TTurn,
  options: MatchHistoryOptions = {}
): number {
  const { claimedIndices } = options;
  const floorIndex = Math.max(0, options.minHistoryIndex ?? 0);

  // 1. Exact ID match (prefer indices at/after floorIndex to preserve monotonic order,
  //    then fall back to any unclaimed exact ID so a partial cache containing this turn
  //    still reconciles without duplicating).
  for (let i = floorIndex; i < historyTurns.length; i += 1) {
    if (!claimedIndices?.has(i) && historyTurns[i].id === candidate.id) {
      return i;
    }
  }
  for (let i = 0; i < Math.min(floorIndex, historyTurns.length); i += 1) {
    if (!claimedIndices?.has(i) && historyTurns[i].id === candidate.id) {
      return i;
    }
  }

  const explicitBase =
    typeof options.baseHistoryTurnCount === "number" &&
    options.baseHistoryTurnCount >= 0
      ? options.baseHistoryTurnCount
      : undefined;
  const candidateSlot =
    typeof candidate.baseHistoryTurnCount === "number" &&
    candidate.baseHistoryTurnCount >= 0
      ? candidate.baseHistoryTurnCount
      : undefined;
  const effectiveSlot = explicitBase ?? candidateSlot;
  const minIndex = Math.max(floorIndex, effectiveSlot ?? 0);

  const candidatePrompt = normalizePromptForDedup(candidate.userPrompt);
  const candidateAnswer = normalizeAnswerForDedup(candidate.answerMarkdown);

  // 2. Empty-prompt turns (image-only submits or daemon-initiated / reconnected turns)
  if (!candidatePrompt) {
    if (candidate.isLive) {
      const lastIdx = historyTurns.length - 1;
      if (lastIdx < minIndex || claimedIndices?.has(lastIdx)) {
        return -1;
      }
      const lastTurn = historyTurns[lastIdx];
      const lastPrompt = normalizePromptForDedup(lastTurn.userPrompt);
      if (
        isImageOnlyOrEmptyPrompt(lastPrompt) ||
        explicitBase !== undefined ||
        (candidateAnswer.length > 0 &&
          answersMatchForDedup(lastTurn.answerMarkdown, candidate.answerMarkdown))
      ) {
        return lastIdx;
      }
      return -1;
    }

    // Settled empty-prompt turn: prefer exact submission slot first, then scan backwards
    // across unclaimed history turns (not only the trailing turn) so Turn 1 stays matched
    // after Turn 2 arrives.
    if (
      effectiveSlot !== undefined &&
      effectiveSlot >= floorIndex &&
      effectiveSlot < historyTurns.length &&
      !claimedIndices?.has(effectiveSlot)
    ) {
      const slotTurn = historyTurns[effectiveSlot];
      const slotPrompt = normalizePromptForDedup(slotTurn.userPrompt);
      if (
        (candidateAnswer.length > 0 &&
          answersMatchForDedup(slotTurn.answerMarkdown, candidate.answerMarkdown)) ||
        (isImageOnlyOrEmptyPrompt(slotPrompt) &&
          (!hasAssistantContent(slotTurn) ||
            !candidateAnswer ||
            answersMatchForDedup(slotTurn.answerMarkdown, candidate.answerMarkdown)))
      ) {
        return effectiveSlot;
      }
    }

    for (let i = historyTurns.length - 1; i >= minIndex; i -= 1) {
      if (claimedIndices?.has(i)) continue;
      const historyTurn = historyTurns[i];
      const historyPrompt = normalizePromptForDedup(historyTurn.userPrompt);
      if (
        candidateAnswer.length > 0 &&
        answersMatchForDedup(historyTurn.answerMarkdown, candidate.answerMarkdown)
      ) {
        return i;
      }
      if (
        isImageOnlyOrEmptyPrompt(historyPrompt) &&
        (!hasAssistantContent(historyTurn) || !candidateAnswer)
      ) {
        return i;
      }
    }
    return -1;
  }

  // 3. Active streaming turn: in the Rust engine a running turn is always at the tail
  //    of the transcript and must never overwrite an earlier non-trailing turn or an
  //    already-completed trailing turn whose response conflicts with the live stream.
  if (candidate.isLive) {
    const lastIdx = historyTurns.length - 1;
    if (lastIdx >= minIndex && !claimedIndices?.has(lastIdx)) {
      const lastTurn = historyTurns[lastIdx];
      const lastAnswer = normalizeAnswerForDedup(lastTurn.answerMarkdown);
      const lastLooksCompleted =
        lastAnswer.length > 0 &&
        (Boolean(lastTurn.workedDuration) ||
          (candidateAnswer.length > 0 &&
            !answersMatchForDedup(
              lastTurn.answerMarkdown,
              candidate.answerMarkdown
            )));
      if (
        promptsMatchForDedup(lastTurn.userPrompt, candidatePrompt) &&
        (!lastLooksCompleted ||
          (candidateAnswer.length > 0 &&
            answersMatchForDedup(
              lastTurn.answerMarkdown,
              candidate.answerMarkdown
            )))
      ) {
        return lastIdx;
      }
    }
    return -1;
  }

  // 4. Settled turn with non-empty prompt:
  //    Prefer 1-to-1 match at its recorded submission slot when unclaimed, prompt matches,
  //    and answers do not conflict (protecting against stale slot 0 colliding with Turn 1).
  if (
    effectiveSlot !== undefined &&
    effectiveSlot >= floorIndex &&
    effectiveSlot < historyTurns.length &&
    !claimedIndices?.has(effectiveSlot)
  ) {
    const slotTurn = historyTurns[effectiveSlot];
    if (
      promptsMatchForDedup(slotTurn.userPrompt, candidatePrompt) &&
      (!hasAssistantContent(slotTurn) ||
        !candidateAnswer ||
        answersMatchForDedup(slotTurn.answerMarkdown, candidate.answerMarkdown))
    ) {
      return effectiveSlot;
    }
  }

  //    Otherwise scan backwards down to minIndex for an unclaimed matching turn.
  for (let i = historyTurns.length - 1; i >= minIndex; i -= 1) {
    if (claimedIndices?.has(i)) continue;
    const historyTurn = historyTurns[i];
    if (!promptsMatchForDedup(historyTurn.userPrompt, candidatePrompt)) {
      continue;
    }
    if (!hasAssistantContent(historyTurn)) {
      return i;
    }
    if (answersMatchForDedup(historyTurn.answerMarkdown, candidate.answerMarkdown)) {
      return i;
    }
    if (
      i === historyTurns.length - 1 &&
      !candidateAnswer &&
      hasAssistantContent(historyTurn)
    ) {
      return i;
    }
  }
  return -1;
}

function mergeSettledMetadata<TTurn extends ReconcilableTurnLike>(
  historyEntry: TTurn,
  settled: TTurn
): TTurn {
  const needsDuration =
    !historyEntry.workedDuration && Boolean(settled.workedDuration);
  const needsRefFiles =
    !historyEntry.userRefFiles && Boolean(settled.userRefFiles);
  const historyHasRealCredits =
    Boolean(historyEntry.credits) && historyEntry.credits !== "0.00 cr";
  const settledHasRealCredits =
    Boolean(settled.credits) &&
    (settled.credits !== "0.00 cr" || !historyEntry.credits);
  const needsCredits = !historyHasRealCredits && settledHasRealCredits;
  const needsCreditsExact =
    !historyEntry.creditsExact && Boolean(settled.creditsExact);
  const needsKvCache =
    (!historyEntry.kvCachePct || historyEntry.kvCachePct <= 0) &&
    typeof settled.kvCachePct === "number" &&
    settled.kvCachePct > 0;
  const needsKvCacheMissReason =
    !historyEntry.kvCacheMissReason && Boolean(settled.kvCacheMissReason);
  const needsModelFallbackNotice =
    !historyEntry.modelFallbackNotice && Boolean(settled.modelFallbackNotice);
  if (
    !needsDuration &&
    !needsRefFiles &&
    !needsCredits &&
    !needsCreditsExact &&
    !needsKvCache &&
    !needsKvCacheMissReason &&
    !needsModelFallbackNotice
  ) {
    return historyEntry;
  }
  return {
    ...historyEntry,
    ...(needsDuration ? { workedDuration: settled.workedDuration } : {}),
    ...(needsRefFiles ? { userRefFiles: settled.userRefFiles } : {}),
    ...(needsCredits ? { credits: settled.credits } : {}),
    ...(needsCreditsExact ? { creditsExact: settled.creditsExact } : {}),
    ...(needsKvCache ? { kvCachePct: settled.kvCachePct } : {}),
    ...(needsKvCacheMissReason
      ? { kvCacheMissReason: settled.kvCacheMissReason }
      : {}),
    ...(needsModelFallbackNotice
      ? { modelFallbackNotice: settled.modelFallbackNotice }
      : {}),
  };
}

function overlayLiveWithHistoryPrompt<TTurn extends ReconcilableTurnLike>(
  live: TTurn,
  historyEntry: TTurn
): TTurn {
  const needsPrompt =
    !live.userPrompt.trim() && Boolean(historyEntry.userPrompt.trim());
  const needsRefFiles =
    !live.userRefFiles && Boolean(historyEntry.userRefFiles);
  if (!needsPrompt && !needsRefFiles) {
    return live;
  }
  return {
    ...live,
    ...(needsPrompt ? { userPrompt: historyEntry.userPrompt } : {}),
    ...(needsRefFiles ? { userRefFiles: historyEntry.userRefFiles } : {}),
  };
}

function dedupeCompletedTurns<TTurn extends ReconcilableTurnLike>(
  completedLiveTurns: readonly TTurn[] | undefined,
  liveTurnId: string | undefined
): TTurn[] {
  if (!completedLiveTurns?.length) return [];
  const byId = new Map<string, number>();
  const deduped: TTurn[] = [];
  for (const turn of completedLiveTurns) {
    if (liveTurnId && turn.id === liveTurnId) {
      continue;
    }
    const existingIdx = byId.get(turn.id);
    if (existingIdx !== undefined) {
      deduped[existingIdx] = turn;
    } else {
      byId.set(turn.id, deduped.length);
      deduped.push(turn);
    }
  }
  return deduped;
}

/**
 * Reconciles durable `sessions.history` turns with local optimistic/streaming turns.
 *
 * Guarantees:
 * 1. Preserves strict chronological engine order: an unmatched earlier turn is
 *    anchored before any later matched turn rather than appended to the tail.
 * 2. Never renders a duplicate user prompt bubble when `sessions.history` resolves
 *    while a turn is still streaming (replaces the trailing history stub with `liveTurn`),
 *    and never lets a streaming `liveTurn` overwrite an earlier completed turn.
 * 3. Preserves intentional repeated identical prompts via `baseHistoryTurnCount` and 1-to-1 matching.
 * 4. Keeps a settled `liveTurn` / `completedLiveTurn` visible until durable history actually
 *    contains the assistant output, then retires the local copy while preserving unpersisted metadata.
 */
export function reconcileChatTurns<TTurn extends ReconcilableTurnLike>(
  input: ReconcileChatTurnsInput<TTurn>
): TTurn[] {
  const historyTurns = input.historyTurns;
  const mergedHistory: TTurn[] = [...historyTurns];
  const claimedIndices = new Set<number>();

  const live = input.liveTurn ?? null;
  const completedList = dedupeCompletedTurns(
    input.completedLiveTurns,
    live?.id
  );

  interface LocalEntry {
    turn: TTurn;
    isInputLive: boolean;
    matchIdx: number;
  }

  const localEntries: LocalEntry[] = completedList.map((turn) => ({
    turn,
    isInputLive: false,
    matchIdx: -1,
  }));
  if (live) {
    localEntries.push({
      turn: live,
      isInputLive: true,
      matchIdx: -1,
    });
  }

  // Match all local turns monotonically against the durable history slice only,
  // tracking matched indices so unmatched earlier turns can be anchored accurately.
  let minHistoryIndex = 0;
  for (const entry of localEntries) {
    const matchIdx = findMatchingHistoryIndex(historyTurns, entry.turn, {
      baseHistoryTurnCount: entry.isInputLive
        ? input.baseHistoryTurnCount
        : undefined,
      minHistoryIndex,
      claimedIndices,
    });

    entry.matchIdx = matchIdx;
    if (matchIdx >= 0) {
      claimedIndices.add(matchIdx);
      minHistoryIndex = Math.max(minHistoryIndex, matchIdx + 1);

      const historyEntry = mergedHistory[matchIdx];
      if (entry.turn.isLive) {
        mergedHistory[matchIdx] = overlayLiveWithHistoryPrompt(
          entry.turn,
          historyEntry
        );
      } else if (
        !hasAssistantContent(historyEntry) &&
        hasAssistantContent(entry.turn)
      ) {
        mergedHistory[matchIdx] = overlayLiveWithHistoryPrompt(
          entry.turn,
          historyEntry
        );
      } else if (hasAssistantContent(historyEntry)) {
        mergedHistory[matchIdx] = mergeSettledMetadata(historyEntry, entry.turn);
      }
    }
  }

  // Place every unmatched local turn immediately BEFORE the earliest history turn
  // matched by a chronologically later local turn (or at the tail if none matched later).
  // This guarantees an earlier local turn can never invert after a later turn.
  const insertBefore = new Map<number, TTurn[]>();
  const nextMatchedIndex: number[] = new Array(localEntries.length).fill(-1);
  let upcomingAnchor = mergedHistory.length;
  for (let i = localEntries.length - 1; i >= 0; i -= 1) {
    const m = localEntries[i].matchIdx;
    if (m >= 0) {
      upcomingAnchor = m;
    } else {
      nextMatchedIndex[i] = upcomingAnchor;
    }
  }

  for (let i = 0; i < localEntries.length; i += 1) {
    if (localEntries[i].matchIdx >= 0) continue;
    const anchor = nextMatchedIndex[i];
    const bucket = insertBefore.get(anchor);
    if (bucket) {
      bucket.push(localEntries[i].turn);
    } else {
      insertBefore.set(anchor, [localEntries[i].turn]);
    }
  }

  const result: TTurn[] = [];
  for (let i = 0; i < mergedHistory.length; i += 1) {
    const before = insertBefore.get(i);
    if (before) {
      result.push(...before);
    }
    result.push(mergedHistory[i]);
  }
  const tail = insertBefore.get(mergedHistory.length);
  if (tail) {
    result.push(...tail);
  }
  return result;
}

/**
 * Determines whether a live streaming turn is stale because the daemon reports
 * the session as `idle` and no stream frames have arrived within the grace window.
 */
export function shouldClearStaleLiveTurn(
  input: StaleLiveTurnCheckInput
): boolean {
  if (!input.liveTurn?.isLive) return false;
  const status = (input.sessionStatus ?? "").trim().toLowerCase();
  if (status !== "idle") return false;
  const now = input.nowMs ?? Date.now();
  const grace = input.gracePeriodMs ?? 2_500;
  const lastEvent = input.lastEventAtMs ?? 0;
  return now - lastEvent >= grace;
}
