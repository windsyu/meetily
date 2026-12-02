import React, { useState } from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { TranscriptModelProps } from '../../src/components/TranscriptSettings';

const originals = await Promise.all([
  '@tauri-apps/api/core',
  '../../src/components/ui/select',
].map(async path => [path, { ...await import(path) }] as const));

const model = 'qwen-audio-3.1-asr-flash-streaming';
const invoke = mock(async (_command: string, _args: Record<string, unknown>) => {});
const SelectPart = ({ children }: React.PropsWithChildren) => <>{children}</>;
const ProviderSelect = (props: React.PropsWithChildren<{ value: string; onValueChange: (value: string) => void }>) => <>{props.children}</>;

mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('../../src/components/ui/select', () => ({
  Select: ProviderSelect,
  SelectContent: SelectPart,
  SelectItem: SelectPart,
  SelectTrigger: SelectPart,
  SelectValue: SelectPart,
}));

const { TranscriptSettings } = await import('../../src/components/TranscriptSettings');

afterAll(() => {
  for (const [path, exports] of originals) mock.module(path, () => exports);
});

test('registers Bailian, restores key status without revealing the key, and switches back to Groq', async () => {
  let saved: TranscriptModelProps = { provider: 'groq', model: 'whisper-large-v3' };
  function Settings() {
    const [config, setConfig] = useState(saved);
    return <TranscriptSettings transcriptModelConfig={config} setTranscriptModelConfig={updated => {
      saved = updated;
      setConfig(updated);
    }} />;
  }

  let renderer: ReactTestRenderer | undefined;
  const select = () => renderer!.root.findByType(ProviderSelect).props;
  const input = (role: string) => renderer!.root.findAllByType('input')
    .find(node => node.props.id.endsWith(`-${role}`))!.props;
  const submit = async () => act(async () => renderer!.root.findByType('form').props.onSubmit({ preventDefault() {} }));
  try {
    await act(async () => { renderer = create(<Settings />); });
    await act(async () => select().onValueChange('dashscope'));
    expect(input('model').value).toBe(model);
    expect(input('model').readOnly).toBeTrue();
    await act(async () => input('workspace').onChange({ target: { value: ' llm-fixture ' } }));
    await act(async () => input('api-key').onChange({ target: { value: 'fixture-key' } }));
    await submit();
    expect(invoke).toHaveBeenLastCalledWith('api_save_transcript_config', {
      provider: 'dashscope', model, workspaceId: 'llm-fixture', apiKey: 'fixture-key',
    });
    expect(saved).toEqual({ provider: 'dashscope', model, workspaceId: 'llm-fixture', hasApiKey: true });

    await act(async () => renderer!.unmount());
    await act(async () => { renderer = create(<Settings />); });
    expect(select().value).toBe('dashscope');
    expect(input('workspace').value).toBe('llm-fixture');
    expect(input('api-key').value).toBe('');
    expect(input('api-key').placeholder).toContain('保留');
    await submit();
    expect(invoke).toHaveBeenLastCalledWith('api_save_transcript_config', {
      provider: 'dashscope', model, workspaceId: 'llm-fixture', apiKey: null,
    });

    await act(async () => select().onValueChange('cloud'));
    await submit();
    expect(invoke).toHaveBeenLastCalledWith('api_save_transcript_config', {
      provider: 'groq', model: 'whisper-large-v3', apiKey: null,
    });
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
  }
});
