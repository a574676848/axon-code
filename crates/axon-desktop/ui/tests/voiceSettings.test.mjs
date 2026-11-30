import test from 'node:test';
import assert from 'node:assert/strict';
import {
  applyVoiceProtocolDefaults,
  EMPTY_VOICE_CHANNEL,
  EMPTY_VOICE_MODEL,
  normalizeVoiceSubmission,
  toVoiceChannelInput,
  toVoiceModelInput,
  validateVoiceChannelDraft,
  voiceProtocolOptions,
  voiceRoleOptions,
  voiceTransportOptions,
} from '../src/components/settings/voiceOptions.ts';

/*
 * 语音设置页纯逻辑契约：供应商选项与默认值联动、仅 ASR / TTS 角色约束、
 * 本地校验与提交归一化。
 */

test('供应商、传输链路与语音能力候选只包含权威值（火山与百炼、ASR 与 TTS）', () => {
  const protocols = voiceProtocolOptions().map((item) => item.value);
  assert.deepEqual(protocols, ['volcengine-ark-multimodal', 'dashscope']);

  const transports = voiceTransportOptions().map((item) => item.value);
  assert.deepEqual(transports, ['websocket', 'http']);

  const roles = voiceRoleOptions().map((item) => item.value);
  assert.deepEqual(roles, ['asr', 'tts']);
});

test('切换供应商时仅联动未手改的默认地址与默认密钥变量', () => {
  const bailian = applyVoiceProtocolDefaults(EMPTY_VOICE_CHANNEL, 'dashscope');
  assert.equal(bailian.baseUrl, 'wss://dashscope.aliyuncs.com/api-ws/v1/inference');
  assert.equal(bailian.apiKeyEnv, 'DASHSCOPE_API_KEY');

  const custom = {
    ...EMPTY_VOICE_CHANNEL,
    baseUrl: 'wss://custom.example.invalid/voice',
    apiKeyEnv: 'CUSTOM_KEY',
  };
  const switched = applyVoiceProtocolDefaults(custom, 'dashscope');
  assert.equal(switched.baseUrl, 'wss://custom.example.invalid/voice');
  assert.equal(switched.apiKeyEnv, 'CUSTOM_KEY');
});

test('草稿校验拦住空名、重名、非法协议、非法角色、缺音色与语速越界', () => {
  const baseChannel = {
    ...EMPTY_VOICE_CHANNEL,
    name: 'volcengine',
    protocol: 'volcengine-ark-multimodal',
    baseUrl: 'wss://openspeech.bytedance.com',
  };
  const validTts = {
    ...EMPTY_VOICE_MODEL,
    name: 'doubao-tts',
    id: 'seed-tts-2.0',
    role: 'tts',
    voice: 'zh_female_shuangkuaisisi_uranus_bigtts',
    speechRate: 0,
  };
  const validAsr = {
    ...EMPTY_VOICE_MODEL,
    name: 'doubao-asr',
    id: 'volc.seedasr.sauc.duration',
    role: 'asr',
    voice: '',
    speechRate: 0,
  };

  assert.equal(validateVoiceChannelDraft(baseChannel, [validTts, validAsr], [], []), null);
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, name: '   ' }, [], [], []) ?? '',
    /名称/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [], ['volcengine'], []) ?? '',
    /重复/,
  );
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, protocol: 'openai' }, [], [], []) ?? '',
    /不支持/,
  );
  assert.match(
    validateVoiceChannelDraft({ ...baseChannel, baseUrl: 'ftp://invalid' }, [], [], []) ?? '',
    /ws:\/\//,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, role: 'realtime' }], [], []) ?? '',
    /asr 或 tts/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, voice: '  ' }], [], []) ?? '',
    /音色/,
  );
  assert.match(
    validateVoiceChannelDraft(baseChannel, [{ ...validTts, speechRate: 120 }], [], []) ?? '',
    /-50 到 100/,
  );
});

test('提交归一化修剪空白、清空空可选项并剥离 ASR 残留的 TTS 参数', () => {
  const normalized = normalizeVoiceSubmission(
    {
      ...EMPTY_VOICE_CHANNEL,
      name: '  volcengine  ',
      baseUrl: '  wss://openspeech.bytedance.com  ',
      apiKeyEnv: '   ',
      websocketUrl: '   ',
      weight: 0,
    },
    [
      {
        ...EMPTY_VOICE_MODEL,
        name: '  doubao-asr  ',
        id: '  volc.seedasr.sauc.duration  ',
        role: '  asr  ',
        voice: 'stale-voice',
        speechRate: 30,
        weight: 0,
      },
    ],
  );
  assert.equal(normalized.channel.name, 'volcengine');
  assert.equal(normalized.channel.apiKeyEnv, null);
  assert.equal(normalized.channel.websocketUrl, null);
  assert.equal(normalized.channel.weight, 1);
  assert.equal(normalized.models[0].name, 'doubao-asr');
  assert.equal(normalized.models[0].voice, '');
  assert.equal(normalized.models[0].speechRate, 0);
  assert.equal(normalized.models[0].weight, 1);
});

test('DTO 转 Input 保持字段完整并钳制最小权重为 1', () => {
  const channelInput = toVoiceChannelInput({
    name: 'bailian',
    enabled: false,
    protocol: 'dashscope',
    baseUrl: 'wss://dashscope.aliyuncs.com/api-ws/v1/inference',
    apiKeyEnv: null,
    apiKeyConfigured: false,
    wireTransport: 'websocket',
    websocketUrl: null,
    priority: 10,
    weight: 0,
  });
  assert.equal(channelInput.apiKeyEnv, '');
  assert.equal(channelInput.websocketUrl, '');
  assert.equal(channelInput.weight, 1);

  const modelInput = toVoiceModelInput({
    name: 'qwen-tts',
    channel: 'bailian',
    id: 'qwen-audio-3.1-tts-plus',
    role: 'tts',
    voice: 'Cherry',
    speechRate: 15,
    priority: 5,
    weight: 0,
  });
  assert.equal(modelInput.name, 'qwen-tts');
  assert.equal(modelInput.speechRate, 15);
  assert.equal(modelInput.weight, 1);
});
