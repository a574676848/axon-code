import test from 'node:test';
import assert from 'node:assert/strict';

import { conversationReducer } from '../src/conversation/transcript/reducer.ts';
import { INITIAL_CONVERSATION } from '../src/conversation/transcript/state.ts';
import { workingStatusPrimary } from '../src/conversation/transcript/derive.ts';

/*
 * 工作状态行的口径：装载完成后按本轮真实阶段排一句话，并以轮次序号打头。
 *
 * 阶段按强到弱取第一份成立的事实：工具行在跑、思考流没收口、provider 阶段、正文流式，
 * 全都没有才写中性句。provider 阶段帧是易失帧，工具执行期间根本不会到达，因此「工具」
 * 与「思考」这两份 durable 事实必须盖过上一段请求留下的阶段文案，否则工具跑了半分钟，
 * 状态行还写着模型正在生成。
 *
 * 这里的断言走真实归约：帧喂进去，读回来的就是界面那一刻要显示的句子。
 */

function frame(type, payload) {
    const envelope = {
        schemaVersion: 'axon.wire.v3',
        eventId: `event:${type}:${payload.partId ?? payload.provider ?? ''}`,
        correlationId: type === 'providerStatus' ? `provider:${payload.provider}:${payload.model}` : type,
        session: { sessionId: 'session-1' },
        sequence: 1,
        recordedAtMs: 1_000,
        kind: { type, payload },
    };
    return {
        kind: 'frame',
        subscribeId: 'interaction:external-interaction-1',
        eventType: 'wire_event',
        payloadJson: JSON.stringify(envelope),
        cursor: null,
    };
}

function openTurn() {
    return conversationReducer(INITIAL_CONVERSATION, {
        type: 'open-turn',
        turnId: 'turn-1',
        nowMs: 1_000,
    });
}

/** 把一条帧喂进投影，返回这一轮此刻的状态行主文案（不带轮次前缀）。 */
function advance(state, type, payload) {
    const next = conversationReducer(state, {
        type: 'frames',
        frames: [frame(type, payload)],
        nowMs: 1_100,
    });
    return { state: next, turn: next.turns[next.turns.length - 1], line: workingStatusPrimary(next.turns[next.turns.length - 1]) };
}

/** 一次已经收口的工具调用：只为把「第几个」的计数堆起来。 */
function completedTool(state, partId) {
    const called = advance(state, 'toolCall', {
        partId,
        toolCallId: partId,
        toolName: 'shell_command',
        toolKind: 'shell',
        summary: '执行命令',
        argumentsSummary: '{"command":"ls"}',
    }).state;
    return advance(called, 'toolResult', {
        partId,
        toolCallId: partId,
        status: 'completed',
        summary: 'ok',
    }).state;
}

test('还没有阶段事实时写中性句，不伪造供应商', () => {
    const state = advance(openTurn(), 'userMessage', {
        partId: 'user:external-interaction-1',
        messageId: 'user-message:external-interaction-1',
        content: '继续',
        localFiles: [],
    });
    assert.equal(state.line, '正在准备本轮…');
    assert.ok(!state.line.includes('/'), '没有事实时不能出现任何供应商/模型名');
});

test('等过阈值还没有任何阶段事实时写出等待时长，而不是停在中性准备句', () => {
    const turn = { activity: null, cells: [], elapsedMs: 12_400 };
    assert.equal(workingStatusPrimary(turn, false, 8), '第 8 轮 · 已等待 12 秒，尚未收到首字节');
    assert.equal(workingStatusPrimary({ activity: null, cells: [], elapsedMs: 3_000 }, false), '正在准备本轮…');
});

test('正文装载中写加载句，装载完成才认供应商阶段', () => {
    const generating = { activity: 'sensenova/sensenova-6.8-flash-lite 生成中', cells: [] };
    assert.equal(workingStatusPrimary(null, true, 3), '正在加载会话…');
    assert.equal(workingStatusPrimary(generating, true, 3), '正在加载会话…');
    assert.equal(workingStatusPrimary(null, false), '正在准备本轮…');
});

test('轮次序号只在装载完成后出现，序号未知时不编一个', () => {
    const step = advance(openTurn(), 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    });
    assert.equal(workingStatusPrimary(step.turn, false, 3), '第 3 轮 · amd/Qwen3.8-27B 生成中');
    assert.equal(workingStatusPrimary(step.turn, false, 0), 'amd/Qwen3.8-27B 生成中');
});

test('工具在跑时写工具执行中，渠道与阶段同时在场、不沿用上一段的生成中', () => {
    let state = advance(openTurn(), 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    }).state;
    state = completedTool(state, 'tool-1');
    state = advance(state, 'toolCall', {
        partId: 'tool-2',
        toolCallId: 'tool-2',
        toolName: 'read_file',
        toolKind: 'file',
        summary: '读取文件',
        argumentsSummary: '{"path":"src/main.ts"}',
    }).state;

    const turn = state.turns[state.turns.length - 1];
    assert.equal(turn.activity, 'amd/Qwen3.8-27B 生成中', 'provider 阶段仍是上一段请求留下的');
    assert.equal(
        workingStatusPrimary(turn, false, 2),
        '第 2 轮 · amd/Qwen3.8-27B 工具执行中（第 2 个）',
        '第二个工具在跑，序号要数到 2，渠道也不能被阶段顶掉',
    );
});

test('一条渠道事实都没有时只写阶段，不伪造供应商', () => {
    let state = advance(openTurn(), 'toolCall', {
        partId: 'tool-1',
        toolCallId: 'tool-1',
        toolName: 'read_file',
        toolKind: 'file',
        summary: '读取文件',
        argumentsSummary: '{"path":"src/main.ts"}',
    }).state;
    assert.equal(state.turns[state.turns.length - 1].providerRoute, null);
    assert.equal(workingStatusPrimary(state.turns[state.turns.length - 1], false, 2), '第 2 轮 · 工具执行中（第 1 个）');
});

test('换渠道时渠道取接手的那一家，活动文案仍写全前因后果', () => {
    const step = advance(openTurn(), 'providerStatus', {
        provider: 'sensenova',
        model: 'sensenova-6.8-flash-lite',
        phase: 'failover',
        transport: 'http',
        attemptIndex: 1,
        nextProvider: 'amd',
        nextModel: 'Qwen3.8-27B',
    });
    assert.equal(step.turn.providerRoute, 'amd/Qwen3.8-27B', '这一轮接下来被请求的是目标渠道');
    assert.equal(step.line, 'sensenova/sensenova-6.8-flash-lite → amd/Qwen3.8-27B 正在切换渠道');
});

test('工具收口后回到供应商阶段，不把已完成的行算成在跑', () => {
    let state = completedTool(openTurn(), 'tool-1');
    state = advance(state, 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    }).state;
    assert.equal(workingStatusPrimary(state.turns[state.turns.length - 1], false, 1), '第 1 轮 · amd/Qwen3.8-27B 生成中');
});

test('思考流没收口时写思考中，渠道与生成中都不被顶掉', () => {
    let state = advance(openTurn(), 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    }).state;
    state = advance(state, 'reasoningStart', { partId: 'reasoning-1' }).state;
    assert.equal(
        workingStatusPrimary(state.turns[state.turns.length - 1], false, 1),
        '第 1 轮 · amd/Qwen3.8-27B 思考中',
    );

    state = advance(state, 'reasoningEnd', { partId: 'reasoning-1' }).state;
    assert.equal(
        workingStatusPrimary(state.turns[state.turns.length - 1], false, 1),
        '第 1 轮 · amd/Qwen3.8-27B 生成中',
        '思考收口后回到供应商阶段',
    );
});

test('连接、重试、失败、换渠道与生成各写自己的阶段', () => {
    let state = openTurn();

    let step = advance(state, 'providerStatus', {
        provider: 'sensenova',
        model: 'sensenova-6.8-flash-lite',
        phase: 'connecting',
        transport: 'http',
        attemptIndex: 1,
    });
    state = step.state;
    assert.equal(step.line, 'sensenova/sensenova-6.8-flash-lite 正在连接');

    step = advance(state, 'providerStatus', {
        provider: 'sensenova',
        model: 'sensenova-6.8-flash-lite',
        phase: 'retrying',
        transport: 'http',
        attemptIndex: 2,
    });
    state = step.state;
    assert.equal(step.line, 'sensenova/sensenova-6.8-flash-lite 传输重试（第 2 次）');

    step = advance(state, 'providerStatus', {
        provider: 'sensenova',
        model: 'sensenova-6.8-flash-lite',
        phase: 'failed',
        transport: 'http',
        attemptIndex: 1,
        errorMessage: 'inference exceeds tpm/rpm limit',
    });
    state = step.state;
    assert.equal(
        step.line,
        'sensenova/sensenova-6.8-flash-lite 请求失败：inference exceeds tpm/rpm limit',
    );

    step = advance(state, 'providerStatus', {
        provider: 'sensenova',
        model: 'sensenova-6.8-flash-lite',
        phase: 'failover',
        transport: 'http',
        attemptIndex: 1,
        nextProvider: 'amd',
        nextModel: 'Qwen3.8-27B',
    });
    state = step.state;
    assert.equal(
        step.line,
        'sensenova/sensenova-6.8-flash-lite → amd/Qwen3.8-27B 正在切换渠道',
        '换渠道要同时写出前一家与后一家',
    );

    step = advance(state, 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    });
    assert.equal(step.line, 'amd/Qwen3.8-27B 生成中');
});

test('一条供应商流收口后仍保留真实渠道，不退回配置路由', () => {
    let state = openTurn();
    state = advance(state, 'providerStatus', {
        provider: 'amd',
        model: 'Qwen3.8-27B',
        phase: 'generating',
        transport: 'http',
        attemptIndex: 1,
    }).state;

    const settled = conversationReducer(state, {
        type: 'frames',
        frames: [frame('turnLifecycle', {
            partId: 'generation:stream:amd:Qwen3.8-27B:1',
            turnId: 'provider-stream',
            phase: 'regularTurn',
            status: 'completed',
            title: '生成',
            kind: 'StreamingCompleted',
            uiPhase: 'generation',
            attemptIndex: 1,
        })],
        nowMs: 1_200,
    });
    const turn = settled.turns[settled.turns.length - 1];
    assert.equal(turn.activity, 'amd/Qwen3.8-27B 生成中');
    assert.equal(workingStatusPrimary(turn), 'amd/Qwen3.8-27B 生成中');
});
test('服务端轮次头宣告完成后，本地运行卡按这一份事实收口', () => {
    const opened = advance(openTurn(), 'userMessage', {
        partId: 'user:external-interaction-1',
        messageId: 'user-message:external-interaction-1',
        content: '继续',
        localFiles: [],
    }).state;
    const bound = conversationReducer(opened, {
        type: 'bind',
        turnId: 'turn-1',
        interactionId: 'external-interaction-1',
    });
    const settled = conversationReducer(bound, {
        type: 'server-turn-settled',
        interactionId: 'external-interaction-1',
        status: 'completed',
        nowMs: 9_000,
    });
    const turn = settled.turns[settled.turns.length - 1];
    assert.equal(turn.status, 'completed', '后台委派的终态必须由服务端事实回写，界面不再停在运行中');
    assert.notEqual(turn.elapsedMs, null, '收口要把计时停下，读数落在这一轮上');
});