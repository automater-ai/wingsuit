// SPDX-License-Identifier: MPL-2.0
// Questions an AI holds open for Mini: what the person reads, which question a
// click answers, and what stays on screen when the answer did not count.

import { describe, expect, it } from 'vitest';
import {
  answerAsk,
  closeAnsweredCard,
  controlAsk,
  followSelectedAi,
  forgetWords,
  inAskText,
  isTooSoon,
  noteOnScreen,
  openAsk,
  replyAsk,
  replyDraft,
  showUndeliveredReply,
  typeReply,
  type AskWire,
} from './bar-logic';
import type { MiniBarLayout, TalkBackState, WingsuitAsk, WingsuitState, WingsuitTaskItem } from './contracts/ipc';
import { markCutText } from './dom-patch';
import { BOARDS, FIXTURE_NOW, SAMPLE_V13_WINGSUIT } from './fixtures';
import { bossAlertKey, computeBarSize, renderApp, type View } from './ui/app';

const CLAUDE = 'claude-payments';
const CODEX = 'codex-web-docs';
const COMMAND = 'npm run build:prod\nrsync -a --delete dist/ deploy@staging:/srv/app/';

function ask(over: Partial<WingsuitAsk> = {}): WingsuitAsk {
  return {
    askId: 'ask-7',
    sessionId: CLAUDE,
    provider: 'claude',
    kind: 'command',
    tool: 'Bash',
    text: COMMAND,
    note: null,
    tooLong: false,
    helper: false,
    givesUpSecs: null,
    askedAtMs: FIXTURE_NOW - 5_000,
    ...over,
  };
}

/** The Monitor's list as the host sends it: a chat with a question waits with its first line. */
function fleet(asks: WingsuitAsk[]): WingsuitState {
  const bossDots = SAMPLE_V13_WINGSUIT.bossDots.map((dot) => {
    const first = asks.find((one) => one.sessionId === dot.sessionId);
    return first
      ? { ...dot, state: 'waiting' as const, prompt: first.text.split(/\s+/u).join(' ').slice(0, 60), updatedAtMs: first.askedAtMs }
      : { ...dot, state: 'working' as const };
  });
  return { ...SAMPLE_V13_WINGSUIT, attentionAgents: bossDots.filter((dot) => dot.state === 'waiting').length, bossDots, asks };
}

function page(asks: WingsuitAsk[], over: Partial<View> = {}, barLayout?: MiniBarLayout): View {
  const { state } = BOARDS.StripV13;
  return {
    state: { ...state, wingsuit: fleet(asks), settings: { ...state.settings, ...(barLayout ? { barLayout } : {}) } },
    history: [],
    agents: [],
    tab: 'voice',
    now: FIXTURE_NOW,
    failure: null,
    capturingHotkey: false,
    barMode: 'ticker',
    ...over,
  };
}

const card = (asks: WingsuitAsk[], over: Partial<View> = {}): View =>
  page(asks, { v13ContextCard: { kind: 'alert', sessionId: asks[0]?.sessionId ?? CLAUDE }, ...over });
const actions = (asks: WingsuitAsk[]): View =>
  page(asks, { hdExpanded: true, v13AlertsOpen: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'actions' });
const text = (html: string): string => html.replace(/<[^>]*>/gu, ' ').replace(/\s+/gu, ' ');
/** The start tag of the button with this word on it. */
const button = (html: string, value: string): string | undefined =>
  html.match(/<button[^>]*>/gu)?.find((tag) => tag.includes(`data-value="${value}"`));
const field = (html: string): string => html.match(/<input id="v13-alert-reply-input"[^>]*>/u)?.[0] ?? '';
/** The drawn page, as far as the rule about hasty presses looks at it. */
const drawn = (view: View): ParentNode => {
  const tags = renderApp(view).match(/<[a-z]+[^>]*>/gu) ?? [];
  const having = (selector: string) => tags
    .filter((tag) => tag.includes(selector.slice(1, -1)))
    .map((tag) => ({ dataset: { ask: tag.match(/data-ask="([^"]*)"/u)?.[1] } }));
  return { querySelectorAll: having, querySelector: (selector: string) => having(selector)[0] ?? null } as unknown as ParentNode;
};

const TAKEN = { delivered: true, text: 'Approved. Claude goes on.' };
const refused = (text: string) => ({ delivered: false, text });

type Result = Awaited<ReturnType<AskWire['send']>>;
/** A host that answers when the test says so. */
function host(view: View): AskWire & { time: number; sent: unknown[]; drawn: string[]; filled: string[][]; reply: (result: Result) => void; fail: (error: Error) => void } {
  let settle: { resolve: (result: Result) => void; reject: (error: Error) => void } | undefined;
  const sent: unknown[] = [];
  const drawn: string[] = [];
  const filled: string[][] = [];
  return {
    time: 0,
    now() { return this.time; },
    sent,
    drawn,
    filled,
    send: (answer) => {
      sent.push(answer);
      return new Promise((resolve, reject) => { settle = { resolve, reject }; });
    },
    draw: () => { drawn.push(renderApp(view)); },
    fill: (sessionId, words) => { filled.push([sessionId, words]); },
    failure: () => 'That AI session is no longer waiting.',
    reply: (result) => settle!.resolve(result),
    fail: (error) => settle!.reject(error),
  };
}

describe('what a waiting AI asks', () => {
  it.each([['its card', card], ['the Monitor', actions]])('shows the whole command in %s, not its first line', (_, open) => {
    expect(renderApp(open([ask()]))).toContain(COMMAND);
  });

  it.each([['its card', card], ['the Monitor', actions]])('answers the question on screen and no other in %s', (_, open) => {
    const html = renderApp(open([ask()]));
    for (const value of ['Approve', 'Deny']) {
      expect(button(html, value)).toContain('data-action="watchtower-quick-reply"');
      expect(button(html, value)).toContain(`data-session="${CLAUDE}"`);
      expect(button(html, value)).toContain('data-ask="ask-7"');
    }
    expect(field(html)).toContain('data-ask="ask-7"');
    expect(field(html)).toContain('placeholder="Or tell Claude what to do instead…"');
  });

  it('shows the oldest question of a chat that has several', () => {
    const html = renderApp(card([ask({ text: 'first' }), ask({ askId: 'ask-8', text: 'second' })]));
    expect(button(html, 'Approve')).toContain('data-ask="ask-7"');
    expect(html).toContain('>first<');
    expect(html).not.toContain('>second<');
  });

  it('says who wants what, and where', () => {
    const head = (over: Partial<WingsuitAsk>): string => text(renderApp(card([ask(over)])));
    expect(head({})).toContain('Claude wants to run this in payments-api');
    expect(head({ helper: true })).toContain('A helper of Claude wants to run this in payments-api');
    expect(head({ tool: 'Edit' })).toContain('Claude wants to change a file in payments-api');
    expect(head({ tool: 'WebFetch' })).toContain('Claude wants to use WebFetch in payments-api');
    expect(head({ kind: 'plan', tool: 'ExitPlanMode' })).toContain('Claude’s plan');
    expect(head({ sessionId: CODEX, provider: 'codex' })).toContain('Codex wants to run this in web-docs');
  });

  it("adds the AI's own reason as its words", () => {
    expect(text(renderApp(card([ask({ note: 'Build and copy to staging' })])))).toContain('Claude says: Build and copy to staging');
    expect(text(renderApp(card([ask()])))).not.toContain('Claude says');
  });

  it('offers no Approve for a text that is cut', () => {
    const html = renderApp(card([ask({ tooLong: true })]));
    expect(button(html, 'Approve')).toBeUndefined();
    expect(button(html, 'Deny')).toContain('data-ask="ask-7"');
    expect(text(html)).toContain('Too long to check here. Approve it in Claude.');
  });

  it('points at the rest of a text when its box hides some of it', () => {
    // The hint right behind the box shows only while the box is marked.
    const hint = (lines: string) => renderApp(card([ask({ text: lines })])).match(/<\/div><div class="ask-hint ask-more">([^<]*)<\/div>/u)?.[1];
    expect(hint(COMMAND)).toBe('Scroll to read all 2 lines.');
    expect(hint(`${'echo ok\n'.repeat(45)}`)).toBe('Scroll to read all 45 lines.');
    expect(hint('x'.repeat(2_000))).toBe('Scroll to read all of it.');
    const box = (scrollHeight: number) => {
      const marks = new Set(['data-cut']);
      return { marks, scrollHeight, clientHeight: 240, toggleAttribute: (name: string, on: boolean) => (on ? marks.add(name) : marks.delete(name)) };
    };
    const [cut, whole] = [box(400), box(240)];
    cut.marks.clear();
    markCutText({ querySelectorAll: (selector: string) => (selector === '.ask-text' ? [cut, whole] : []) } as unknown as ParentNode);
    expect([...cut.marks]).toEqual(['data-cut']);
    expect([...whole.marks]).toEqual([]);
  });

  it('shows a command letter by letter, also with letters that run from right to left', () => {
    const box = (over: Partial<WingsuitAsk>): string => renderApp(card([ask(over)])).match(/<div class="(ask-text[^"]*)"/u)?.[1] ?? '';
    for (const tool of ['Bash', 'PowerShell', 'shell']) expect(box({ tool })).toBe('ask-text is-exact');
    // People read what goes into a file, and a plan.
    expect(box({ tool: 'Write' })).toBe('ask-text');
    expect(box({ tool: 'ExitPlanMode', kind: 'plan' })).toBe('ask-text is-prose');
  });

  it('scrolls with the arrow keys while it is in use, also where they move through a list', () => {
    const at = (inside: string) => ({ closest: (selector: string) => (selector === inside ? {} : null) }) as unknown as EventTarget;
    expect(inAskText(at('.ask-text'))).toBe(true);
    expect(inAskText(at('.wt-row'))).toBe(false);
    expect(inAskText(null)).toBe(false);
    expect(inAskText({} as EventTarget)).toBe(false);
  });

  it('says when the AI asks the person itself', () => {
    const codex = ask({ sessionId: CODEX, provider: 'codex', givesUpSecs: 30 });
    expect(text(renderApp(card([codex])))).toContain('No answer within 30 seconds? Then Codex asks you itself.');
    expect(text(renderApp(card([ask()])))).not.toContain('No answer within');
  });

  it('says it for a question with choices too', () => {
    const view = card([ask({ kind: 'question', tool: 'AskUserQuestion', helper: true, givesUpSecs: 30 })]);
    const ws = view.state.wingsuit!;
    const questions = [{ id: 'ask-7-1', question: 'Which database?', options: [{ label: 'Postgres' }, { label: 'SQLite' }] }];
    ws.bossDots = ws.bossDots.map((dot) => (dot.sessionId === CLAUDE ? { ...dot, promptKind: 'question', questions } : dot));
    const html = renderApp(view);
    expect(html).toContain('data-action="v13-qa-pick"');
    expect(text(html)).toContain('No answer within 30 seconds? Then Claude asks you itself.');
  });

  it('escapes what the AI wrote', () => {
    const html = renderApp(card([ask({ text: 'echo "<img src=x>"', note: '<b>safe</b>', tool: '<i>' })]));
    expect(html).toContain('echo &quot;&lt;img src=x&gt;&quot;');
    expect(html).not.toMatch(/<img src=x>|<b>safe|<i>/u);
  });

  it('gives a long command more room', () => {
    const height = (lines: number): number => computeBarSize(card([ask({ text: 'line\n'.repeat(lines) })])).height;
    expect(height(8)).toBeGreaterThan(height(1));
    expect(height(400)).toBe(height(200));
  });
});

describe('places with room for one line', () => {
  it('leads from the collapsed bar to the whole question', () => {
    const html = renderApp(page([ask()]));
    expect(button(html, 'Approve')).toBeUndefined();
    expect(html).toMatch(new RegExp(`data-action="v13-open-alert-card" data-session="${CLAUDE}">Answer<`, 'u'));
  });

  it('leads there from the overview and from further rows', () => {
    const both = [ask(), ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex', text: 'cargo publish', askedAtMs: FIXTURE_NOW - 9_000 })];
    const overview = renderApp(page(both, { hdExpanded: true, v13AlertsOpen: true, v13DrawerTab: 'alerts', v13AlertsFilter: 'all' }));
    expect(button(overview, 'Approve')).toBeUndefined();
    expect(button(overview, 'Deny')).toBeUndefined();
    expect(overview).toContain(`data-action="v13-open-alert-card" data-session="${CLAUDE}">Answer<`);

    const monitor = renderApp(actions(both));
    expect(monitor).toContain(`data-action="v13-open-alert-card" data-session="${CODEX}">Answer<`);
    expect(monitor.match(/data-value="Approve"/gu)).toHaveLength(1);
  });

  it('counts the same command asked again as a new alert', () => {
    const before = bossAlertKey(fleet([ask()]));
    expect(before).not.toBeNull();
    expect(bossAlertKey(fleet([ask({ askId: 'ask-9' })]))).not.toBe(before);
  });
});

describe('the older bars', () => {
  it('lead from the strip and from the open bar to the whole question', () => {
    for (const over of [{}, { hdExpanded: true, hdManualExpanded: true }]) {
      const html = renderApp(page([ask()], over, 'hybrid'));
      expect(button(html, 'Approve')).toBeUndefined();
      expect(html).toContain(`data-action="v13-open-alert-card" data-session="${CLAUDE}">Answer<`);
    }
  });

  it('open their list of AIs at the one that asks', () => {
    const both = [ask(), ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex', text: 'cargo publish', askedAtMs: FIXTURE_NOW - 1_000 })];
    const view = page(both, { hdExpanded: true, hdManualExpanded: true }, 'hybrid');
    openAsk(view, CODEX);
    const html = renderApp(view);
    expect(html).toContain('>cargo publish<');
    expect(button(html, 'Approve')).toContain('data-ask="ask-8"');
    expect(button(html, 'Deny')).toContain('data-ask="ask-8"');
    expect(html.match(/<input id="wt-reply-input"[^>]*>/u)?.[0]).toContain('data-ask="ask-8"');
    expect(html).not.toContain('data-value="Run tests"');
  });

  const listField = (view: View): string => renderApp(view).match(/<input id="wt-reply-input"[^>]*>/u)?.[0] ?? '';
  const codex = ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex', text: 'cargo publish', askedAtMs: FIXTURE_NOW - 1_000 });

  it('keep typed words with the AI they were typed for', () => {
    const view = page([ask(), codex], {}, 'hybrid');
    openAsk(view, CLAUDE);
    typeReply(view, CLAUDE, 'ask-7', 'Use staging');
    expect(listField(view)).toContain('value="Use staging"');
    openAsk(view, CODEX);
    expect(listField(view)).toContain('value=""');
    // A field that keeps its text while it is in use must not be the same one for two AIs.
    expect(listField(view)).toContain(`data-render-key="wt-reply:${CODEX}"`);
  });

  it('tell when an answer did not count, and keep the words for the next try', async () => {
    const view = page([ask()], {}, 'hybrid');
    openAsk(view, CLAUDE);
    typeReply(view, CLAUDE, 'ask-7', 'Use staging');
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Use staging' }, wire);
    wire.reply(refused('Claude did not confirm your answer. Look there.'));
    await answered;
    expect(text(wire.drawn.at(-1)!)).toContain('Claude did not confirm your answer. Look there.');
    openAsk(view, CLAUDE);
    expect(listField(view)).toContain('value="Use staging"');
    expect(replyAsk(view, CLAUDE, 'ask-9')).toBe('ask-7');
  });

  it('keep words for a question that is gone out of the next one', async () => {
    for (const [then, before] of [[[], ''], [[ask({ askId: 'ask-9' })], 'The question before: ']] as const) {
      const view = page([ask()], {}, 'hybrid');
      const wire = host(view);
      const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Use staging' }, wire);
      view.state = { ...view.state, wingsuit: fleet([...then]) };
      wire.reply(refused('Claude was already answered. Mini changed nothing.'));
      await answered;
      expect(view.wingsuitHint).toBe(`${before}Claude was already answered. Mini changed nothing. You wrote: Use staging`);
      expect(replyDraft(view, CLAUDE)).toBe('');
    }
  });

  it('stay at the same AI when their list is sorted anew', () => {
    const view = page([ask(), codex], {}, 'hybrid');
    openAsk(view, CODEX);
    const before = view.state.wingsuit;
    view.state = { ...view.state, wingsuit: fleet([codex]) };
    followSelectedAi(view, before);
    expect(renderApp(view)).toContain('>cargo publish<');
    expect(view.watchtowerSelected).toBe(0);
  });

  it('show the whole command there and make room for it', () => {
    const view = page([ask()], { barPopover: 'watchtower' }, 'hybrid');
    expect(renderApp(view)).toContain(COMMAND);
    expect(computeBarSize(view, 420).height).toBe(420);
  });

  it('answer one question with its choices, and send the person to the AI for several', () => {
    const asking = (questions: { id: string; question: string; multiSelect?: boolean; options: { label: string; description?: string }[] }[]): string => {
      const view = page([ask({ kind: 'question', tool: 'AskUserQuestion', text: 'Which database?' })], { barPopover: 'watchtower' }, 'hybrid');
      const ws = view.state.wingsuit!;
      ws.bossDots = ws.bossDots.map((dot) => (dot.sessionId === CLAUDE ? { ...dot, promptKind: 'question', questions } : dot));
      return renderApp(view);
    };
    const one = { id: 'ask-7-1', question: 'Which database?', options: [{ label: 'Postgres' }, { label: 'SQLite' }] };
    expect(button(asking([one]), 'SQLite')).toContain('data-ask="ask-7"');
    expect(button(asking([one]), 'Approve')).toBeUndefined();
    expect(text(asking([one]))).toContain('Claude asks you in payments-api');
    expect(text(asking([one]))).not.toContain('AskUserQuestion');

    // The buttons have no room for what a choice means, and several choices have no buttons.
    const [postgres, sqlite] = one.options;
    const explained = { ...one, options: [{ ...postgres, description: 'Needs a server' }, sqlite, { label: 'None', description: 'Files only' }] };
    expect(asking([explained])).toContain('>Which database?\nPostgres: Needs a server\nNone: Files only</div>');
    expect(asking([{ ...explained, multiSelect: true }])).toContain('>Which database?\nPostgres: Needs a server\nSQLite\nNone: Files only</div>');

    const several = asking([one, { ...one, id: 'ask-7-2', question: 'Which region?' }]);
    expect(button(several, 'SQLite')).toBeUndefined();
    expect(text(several)).toContain('Claude asks several things. Answer them in Claude.');
  });
});

describe('pressing a button', () => {
  it('does not count right after another question took its place', async () => {
    const view = card([ask()]);
    const wire = host(view);
    noteOnScreen(view, drawn(view), 1_000);
    view.state = { ...view.state, wingsuit: fleet([ask({ askId: 'ask-8', text: 'rm -rf build' })]) };
    noteOnScreen(view, drawn(view), 5_000);
    // Drawn again, it is still the same question.
    noteOnScreen(view, drawn(view), 5_600);
    const press = () => answerAsk(view, { sessionId: CLAUDE, askId: 'ask-8', reply: 'Approve' }, wire);
    wire.time = 5_400;
    expect(await press()).toBe(false);
    expect([wire.sent, wire.drawn, view.v13QaBusy]).toEqual([[], [], undefined]);
    wire.time = 5_700;
    void press();
    expect(wire.sent).toEqual([{ sessionId: CLAUDE, askId: 'ask-8', reply: 'Approve' }]);
  });

  it('does not count for what Control asks right after that took its place', () => {
    const view = card([ask()]);
    const tooSoon = (now: number): boolean => isTooSoon(view, controlAsk(view), now);
    const control = (pendingConfirm: string, now: number): void => {
      view.state = { ...view.state, wingsuit: { ...fleet([ask()]), pendingConfirm } };
      noteOnScreen(view, drawn(view), now);
    };
    noteOnScreen(view, drawn(view), 1_000);
    control('Press Ctrl+W', 5_000);
    expect([tooSoon(5_400), tooSoon(5_700)]).toEqual([true, false]);
    control('Click Delete', 8_000);
    expect([tooSoon(8_400), tooSoon(8_700)]).toEqual([true, false]);
    // The question behind it comes back and has to be read again.
    view.state = { ...view.state, wingsuit: fleet([ask()]) };
    noteOnScreen(view, drawn(view), 9_000);
    expect([isTooSoon(view, 'ask-7', 9_400), isTooSoon(view, 'ask-7', 9_700)]).toEqual([true, false]);
  });

  it('that began on one question does not end on the next', () => {
    // The patcher takes a button with another key for another button.
    const key = (askId: string): string | undefined => button(renderApp(card([ask({ askId })])), 'Approve')?.match(/data-render-key="([^"]+)"/u)?.[1];
    expect([key('ask-7'), key('ask-8')]).toEqual(['ask:ask-7:Approve', 'ask:ask-8:Approve']);
  });

  it('names the question, waits for the AI, then closes the card', async () => {
    const view = card([ask()]);
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Approve' }, wire);
    expect(wire.sent).toEqual([{ sessionId: CLAUDE, askId: 'ask-7', reply: 'Approve' }]);
    expect(button(wire.drawn[0], 'Approve')).toContain(' disabled');
    expect(button(wire.drawn[0], 'Deny')).toContain(' disabled');
    expect(text(wire.drawn[0])).toContain('Sending your answer…');

    expect(await answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Deny' }, wire)).toBe(false);
    expect(wire.sent).toHaveLength(1);

    view.state = { ...view.state, wingsuit: fleet([]) };
    wire.reply(TAKEN);
    expect(await answered).toBe(true);
    expect(view.v13ContextCard).toBeNull();
    expect(view.v13QaBusy).toBe(false);
    expect(wire.drawn.at(-1)).not.toContain('data-render-key="v13-ctx-alert"');
  });

  it('drops typed words only once they arrived', async () => {
    const view = card([ask()]);
    const wire = host(view);
    typeReply(view, CLAUDE, 'ask-7', 'Use the staging database');
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Use the staging database' }, wire);
    expect(replyDraft(view, CLAUDE)).toBe('Use the staging database');
    wire.reply(TAKEN);
    await answered;
    expect(replyDraft(view, CLAUDE)).toBe('');
    // The field keeps its text while it is in use, and the next question may take its place.
    expect(wire.filled).toEqual([[CLAUDE, '']]);
  });

  it('leaves a card and words alone that came in the meantime', async () => {
    const view = card([ask(), ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex' })]);
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Approve' }, wire);
    openAsk(view, CODEX);
    typeReply(view, CODEX, 'ask-8', 'Wait');
    wire.reply(TAKEN);
    await answered;
    expect(view.v13ContextCard).toEqual({ kind: 'alert', sessionId: CODEX });
    expect(replyDraft(view, CODEX)).toBe('Wait');
  });

  it('says so on the card when the answer did not count, with the typed words', async () => {
    const view = actions([ask()]);
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Use staging' }, wire);
    wire.reply(refused('Claude did not confirm your answer. Look there.'));
    expect(await answered).toBe(false);
    const html = wire.drawn.at(-1)!;
    expect(html).toContain('data-render-key="v13-ctx-alert"');
    expect(html).toContain('role="status" aria-live="polite">Claude did not confirm your answer. Look there.</div>');
    expect(field(html)).toContain('value="Use staging"');
    expect(wire.filled).toEqual([[CLAUDE, 'Use staging']]);
    expect(button(html, 'Approve')).not.toContain('disabled');
    expect(replyAsk(view, CLAUDE, 'ask-9')).toBe('ask-7');
  });

  it('says so too when Mini itself could not send it', async () => {
    const view = card([ask()]);
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Approve' }, wire);
    wire.fail(new Error('triage_session_missing'));
    expect(await answered).toBe(false);
    expect(wire.drawn.at(-1)).toContain('>That AI session is no longer waiting.</div>');
    expect(view.v13QaBusy).toBe(false);
  });

  it('keeps words that wait in the field when a button did not count', async () => {
    const view = card([ask()]);
    const wire = host(view);
    typeReply(view, CLAUDE, 'ask-7', 'Use staging');
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'Approve' }, wire);
    wire.reply(refused('Claude did not confirm your answer. Look there.'));
    await answered;
    expect(field(wire.drawn.at(-1)!)).toContain('value="Use staging"');
  });

  it('does not hand words for the question before to this one when a button did not count', async () => {
    const view = card([ask({ askId: 'ask-8' })]);
    typeReply(view, CLAUDE, 'ask-7', 'ok');
    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-8', reply: 'Deny' }, wire);
    wire.reply(refused('Claude did not confirm your answer. Look there.'));
    await answered;
    expect(replyDraft(view, CLAUDE)).toBe('');
    expect(wire.filled).toEqual([[CLAUDE, '']]);
    expect(wire.drawn.at(-1)).toContain('>Claude did not confirm your answer. Look there.</div>');
  });

  it('sends picked choices the same way and leads back to the question they were for', async () => {
    const view = actions([ask({ kind: 'question', tool: 'AskUserQuestion' })]);
    const ws = view.state.wingsuit!;
    const questions = ['Which database?', 'Which region?'].map((question, at) => ({ id: `ask-7-${at + 1}`, question, options: [{ label: 'A' }, { label: 'B' }] }));
    ws.bossDots = ws.bossDots.map((dot) => (dot.sessionId === CLAUDE ? { ...dot, promptKind: 'question', questions } : dot));
    view.v13QaIndex = 1;
    const wire = host(view);
    const picked = [{ questionId: 'ask-7-2', questionText: 'Which region?', selectedOptions: ['B'], customText: null }];
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', picked }, wire);
    expect(wire.sent).toEqual([{ sessionId: CLAUDE, askId: 'ask-7', picked }]);
    wire.reply(refused('Answer every question first.'));
    expect(await answered).toBe(false);
    const html = wire.drawn.at(-1)!;
    expect(html).toContain('data-render-key="v13-ctx-alert"');
    expect(html).toContain('>Answer every question first.</div>');
    expect(html).toContain('>Which region?<');
  });

  describe('when the question is gone', () => {
    async function tooLate(reply: string, then: WingsuitAsk[]): Promise<View> {
      const view = card([ask()]);
      const wire = host(view);
      const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply }, wire);
      view.state = { ...view.state, wingsuit: fleet(then) };
      wire.reply(refused('Claude was already answered. Mini changed nothing.'));
      await answered;
      return view;
    }

    it('only tells, with nothing left to press', async () => {
      const html = renderApp(await tooLate('Use staging', []));
      expect(html).toContain('>Claude was already answered. Mini changed nothing. You wrote: Use staging</div>');
      expect(text(html)).toContain('payments-api');
      expect(button(html, 'Approve')).toBeUndefined();
      expect(field(html)).toBe('');
      expect(text(html)).not.toContain('Needs approval');
      expect(text(renderApp(await tooLate('Approve', [])))).not.toContain('You wrote');
    });

    it('does not show another AI that waits in its place', async () => {
      const html = renderApp(await tooLate('Approve', [ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex', text: 'cargo publish' })]));
      expect(html).toContain('>Claude was already answered. Mini changed nothing.</div>');
      expect(html).not.toContain('data-ask="ask-8"');
    });

    it('says that the note is not about what the chat asks by now', async () => {
      const next = ask({ askId: 'ask-8', text: 'npm publish' });
      const later = await tooLate('Use staging', []);
      later.state = { ...later.state, wingsuit: fleet([next]) };
      for (const view of [await tooLate('Use staging', [next]), later]) {
        const html = renderApp(view);
        expect(html).toContain('>npm publish<');
        expect(button(html, 'Approve')).toContain('data-ask="ask-8"');
        expect(html).toContain('>The question before: Claude was already answered. Mini changed nothing. You wrote: Use staging</div>');
        // Those words were not meant for this question, and typing for it does not take them away.
        expect(field(html)).toContain('value=""');
        typeReply(view, CLAUDE, 'ask-8', 'No');
        expect(renderApp(view)).toContain('You wrote: Use staging</div>');
      }
    });

    it('takes the words out of the field, which may still be in use', async () => {
      const view = card([ask()]);
      const wire = host(view);
      typeReply(view, CLAUDE, 'ask-7', 'ok');
      const answered = answerAsk(view, { sessionId: CLAUDE, askId: 'ask-7', reply: 'ok' }, wire);
      view.state = { ...view.state, wingsuit: fleet([ask({ askId: 'ask-8', text: 'npm publish' })]) };
      wire.reply(refused('Claude is not waiting for this any more.'));
      await answered;
      expect(wire.filled).toEqual([[CLAUDE, '']]);
      expect(replyDraft(view, CLAUDE)).toBe('');
      expect(wire.drawn.at(-1)).toContain('>The question before: Claude is not waiting for this any more. You wrote: ok</div>');
    });

    it('says so beside a question with choices, too', async () => {
      const view = await tooLate('Approve', [ask({ askId: 'ask-8', kind: 'question', tool: 'AskUserQuestion' })]);
      const ws = view.state.wingsuit!;
      const questions = [{ id: 'ask-8-1', question: 'Which region?', options: [{ label: 'A' }, { label: 'B' }] }];
      ws.bossDots = ws.bossDots.map((dot) => (dot.sessionId === CLAUDE ? { ...dot, promptKind: 'question' as const, questions } : dot));
      expect(renderApp(view)).toContain('>The question before: Claude was already answered. Mini changed nothing.</div>');
    });
  });
});

describe('typed words', () => {
  it('stay with the chat they were typed for', () => {
    const codex = ask({ askId: 'ask-8', sessionId: CODEX, provider: 'codex' });
    const view = card([ask(), codex]);
    typeReply(view, CLAUDE, 'ask-7', 'Use staging');
    expect(field(renderApp(view))).toContain('value="Use staging"');
    const other = { ...view, v13ContextCard: { kind: 'alert' as const, sessionId: CODEX } };
    expect(field(renderApp(other))).toContain('value=""');
  });

  it('answer the question they were started for', () => {
    const view = card([ask()]);
    expect(replyAsk(view, CLAUDE, 'ask-7')).toBe('ask-7');
    typeReply(view, CLAUDE, 'ask-7', 'Use');
    typeReply(view, CLAUDE, 'ask-8', 'Use staging');
    expect(replyAsk(view, CLAUDE, 'ask-8')).toBe('ask-7');
    expect(replyAsk(view, CODEX, 'ask-3')).toBe('ask-3');
    typeReply(view, CLAUDE, 'ask-8', '');
    typeReply(view, CLAUDE, 'ask-8', 'No');
    expect(replyAsk(view, CLAUDE, 'ask-8')).toBe('ask-8');
  });

  it('that were started before any question came up answer none', async () => {
    const view = card([]);
    typeReply(view, CLAUDE, undefined, 'ok');
    expect(replyAsk(view, CLAUDE, undefined)).toBeUndefined();
    view.state = { ...view.state, wingsuit: fleet([ask()]) };
    const askId = replyAsk(view, CLAUDE, 'ask-7');
    expect(askId).toBe('');

    const wire = host(view);
    const answered = answerAsk(view, { sessionId: CLAUDE, askId: askId!, reply: 'ok' }, wire);
    wire.reply(refused('Claude asks something else now. Read it first.'));
    await answered;
    const html = wire.drawn.at(-1)!;
    expect(html).toContain('>Claude asks something else now. Read it first. You wrote: ok</div>');
    expect(field(html)).toContain('value=""');
    expect(wire.filled).toEqual([[CLAUDE, '']]);
    expect(replyAsk(view, CLAUDE, 'ask-7')).toBe('ask-7');
  });

  /** What the way without a hook says about a reply it could not hand over. */
  const undelivered = (answer: string): WingsuitTaskItem => ({ ...SAMPLE_V13_WINGSUIT.recentTasks[0], answer, completed: false, awaitingConfirm: null });

  it('that came back for want of a hook do not answer a later question', () => {
    const view = card([]);
    showUndeliveredReply(view, CLAUDE, 'ok', undelivered('Open Claude and answer there.'));
    expect(replyDraft(view, CLAUDE)).toBe('ok');
    view.state = { ...view.state, wingsuit: fleet([ask()]) };
    expect(replyAsk(view, CLAUDE, 'ask-7')).toBe('');
    expect(text(renderApp(view))).not.toContain('Open Claude and answer there.');
  });

  it('are quoted beside a question that came up while they were on their way', () => {
    const view = card([ask()]);
    showUndeliveredReply(view, CLAUDE, 'ok', undelivered('Claude asks something else now. Read it first.'));
    const html = renderApp(view);
    expect(html).toContain('>Claude asks something else now. Read it first. You wrote: ok</div>');
    expect(field(html)).toContain('value=""');
    showUndeliveredReply(view, CLAUDE, 'Approve', undelivered('Claude asks something else now. Read it first.'));
    expect(renderApp(view)).toContain('>Claude asks something else now. Read it first.</div>');
  });

  it('are forgotten for their chat only', () => {
    const view = card([ask()]);
    typeReply(view, CODEX, 'ask-8', 'Wait');
    forgetWords(view, CLAUDE);
    expect(replyDraft(view, CODEX)).toBe('Wait');
    forgetWords(view, CODEX);
    expect(replyDraft(view, CODEX)).toBe('');
  });

  it('are gone when a card opens anew', () => {
    const view = card([ask()]);
    typeReply(view, CLAUDE, 'ask-7', 'Use staging');
    openAsk(view, CLAUDE);
    expect(field(renderApp(view))).toContain('value=""');
  });
});

describe('the card of an AI that was answered in its own app', () => {
  it('closes instead of asking for an approval nobody waits for', () => {
    const view = card([ask()]);
    expect(closeAnsweredCard(view)).toBe(false);
    view.state = { ...view.state, wingsuit: fleet([]) };
    expect(closeAnsweredCard(view)).toBe(true);
    expect(view.v13ContextCard).toBeNull();
  });

  it('stays while it tells, sends or asks for Mini itself', () => {
    const gone = (over: Partial<View>): boolean => closeAnsweredCard(card([], { v13ContextCard: { kind: 'alert', sessionId: CLAUDE }, ...over }));
    expect(gone({ v13QaBusy: true })).toBe(false);
    const note = { sessionId: CLAUDE, text: 'Claude was already answered. Mini changed nothing.', reply: '' };
    expect(gone({ v13ReplyNotice: { ...note, askId: 'ask-7' } })).toBe(false);
    // "Open Claude and answer there" is settled once Claude goes on.
    expect(gone({ v13ReplyNotice: note })).toBe(true);
    const { state } = card([]);
    expect(gone({ state: { ...state, wingsuit: { ...fleet([]), pendingConfirm: 'Press Ctrl+W?' } } })).toBe(false);
    expect(gone({ v13ContextCard: { kind: 'news' } })).toBe(false);
  });
});

describe('turning answers on', () => {
  const PROJECT = { path: '/work/api', name: 'api', hooksInstalled: 3 };
  /** The settings inside the strip: what Mini shows unless somebody picked an older bar. */
  const strip = (over: Partial<TalkBackState>, official = true, more: Partial<View> = {}): string => {
    const view = page([], { hdExpanded: true, v13SettingsOpen: true, v13SettingsTab: 'ai-voice', ...more });
    return renderApp({ ...view, state: { ...view.state, official, talkBack: { ...view.state.talkBack, ...over } } });
  };
  const pages = (over: Partial<TalkBackState>): string[] => {
    const { state } = BOARDS.Agents;
    const view = { ...page([]), state: { ...state, talkBack: { ...state.talkBack, ...over } } };
    return [
      renderApp({ ...view, state: { ...view.state, bar: null }, tab: 'agents' }),
      renderApp({ ...view, windowKind: 'settings', controlsTab: 'voice' }),
      strip(over),
      strip(over, false),
    ];
  };

  it('starts in the settings of the strip', () => {
    for (const official of [true, false]) {
      const html = strip({ projects: [], codexAnswers: null }, official);
      expect(html).toContain('data-action="hooks-add"');
      expect(text(html)).toContain('Claude Code projects Claude asks you here for your OK');
      expect(text(html)).not.toContain('Chats that are already open');
    }
  });

  it('says there when it begins, and can be undone there', () => {
    const html = strip({ projects: [{ ...PROJECT, answersOn: true }], codexAnswers: null });
    expect(html).toContain('<strong>api</strong>');
    expect(html).toContain('data-action="hooks-remove" data-path="/work/api"');
    expect(text(html)).toContain('Chats that are already open pick this up after you restart them.');
  });

  it('says there when it did not work', () => {
    const failure = 'Mini could not open its local port for answers. Restart Mini to try again.';
    expect(strip({ projects: [] }, true, { failure })).toContain(`role="alert">${failure}<`);
    expect(strip({ projects: [] })).not.toContain('role="alert"');
  });

  it('is offered beside a project that was added before', () => {
    for (const html of pages({ projects: [{ ...PROJECT, answersOn: false }], codexAnswers: null })) {
      expect(html).toContain('data-action="answers-on" data-path="/work/api"');
      expect(text(html)).toContain('Turn on answers');
      expect(text(html)).not.toContain('answers on');
    }
  });

  it('is done where they are on', () => {
    for (const html of pages({ projects: [{ ...PROJECT, answersOn: true }], codexAnswers: null })) {
      expect(html).not.toContain('data-action="answers-on"');
      expect(text(html)).toContain('answers on');
      expect(text(html)).not.toContain('Codex asks you');
    }
  });

  it('tells how Codex behaves, once it takes part', () => {
    for (const html of pages({ projects: [{ ...PROJECT, answersOn: true }], codexAnswers: true })) {
      expect(text(html)).toContain('Codex asks you here too. It wants you to confirm that once. Then it waits up to 30 seconds for Mini before it asks you itself.');
      expect(html).not.toContain('data-action="answers-on"');
    }
  });

  it('is offered for Codex when it came later', () => {
    for (const html of pages({ projects: [{ ...PROJECT, answersOn: true }], codexAnswers: false })) {
      expect(html).toContain('data-action="answers-on" data-path="/work/api"');
      expect(text(html)).toContain('Codex does not ask you here yet. Turn on for Codex');
    }
    for (const html of pages({ projects: [{ ...PROJECT, answersOn: false }], codexAnswers: false })) {
      expect(text(html)).not.toContain('Codex does not ask');
    }
  });

  it('says what Mini writes and what the person gets', () => {
    const [agents] = pages({ projects: [], codexAnswers: null });
    expect(text(agents)).toContain('Voice and answers for Claude Code');
    expect(text(agents)).toContain('four entries');
    expect(text(agents)).toContain('Remove takes them out again');
  });
});
