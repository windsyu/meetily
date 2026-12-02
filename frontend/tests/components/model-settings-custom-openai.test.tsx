import React, { useState } from 'react';
import { afterAll, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { ModelConfig } from '../../src/components/ModelSettingsModal';

const originals = await Promise.all([
  '@tauri-apps/api/core',
  '../../src/components/Sidebar/SidebarProvider',
  '../../src/contexts/ConfigContext',
  '../../src/contexts/OllamaDownloadContext',
  '../../src/components/ui/select',
].map(async path => [path, { ...await import(path) }] as const));

afterAll(() => {
  for (const [path, exports] of originals) mock.module(path, () => exports);
});

const invoke = mock(async (command: string, args?: Record<string, unknown>) => {
  switch (command) {
    case 'api_get_auto_generate_setting':
      return true;
    case 'api_test_custom_openai_connection':
      return { status: 'success' };
    case 'api_save_custom_openai_config':
      return { status: 'success', endpoint: `${args?.endpoint}/responses` };
    default:
      throw new Error(`Unexpected command ${command}`);
  }
});
const downloadingModels = new Set<string>();
const SelectPart = ({ children }: React.PropsWithChildren) => <>{children}</>;
const ProviderSelect = (props: React.PropsWithChildren<{ value: string; onValueChange: (value: string) => void }>) => <>{props.children}</>;

mock.module('@tauri-apps/api/core', () => ({ invoke }));
mock.module('../../src/components/Sidebar/SidebarProvider', () => ({ useSidebar: () => ({ serverAddress: null }) }));
mock.module('../../src/contexts/ConfigContext', () => ({ useConfig: () => undefined }));
mock.module('../../src/contexts/OllamaDownloadContext', () => ({
  useOllamaDownload: () => ({ downloadingModels }),
}));
mock.module('../../src/components/ui/select', () => ({
  Select: ProviderSelect,
  SelectContent: SelectPart,
  SelectItem: SelectPart,
  SelectTrigger: SelectPart,
  SelectValue: SelectPart,
}));

const { ModelSettingsModal } = await import('../../src/components/ModelSettingsModal');

test('custom server options restore the saved route and test and save the selected protocol', async () => {
  const endpoint = 'https://example.com/v1';
  const legacyEndpoint = `${endpoint}/responses/?api-version=1`;
  const onSave = mock((_config: ModelConfig) => {});
  const previousStorage = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
  Object.defineProperty(globalThis, 'localStorage', {
    configurable: true,
    value: { getItem: () => null, setItem: () => {} },
  });

  function Settings() {
    const [config, setConfig] = useState<ModelConfig>({
      provider: 'custom-openai',
      whisperModel: 'base',
      model: 'server-model',
      customOpenAIModel: 'server-model',
      customOpenAIEndpoint: legacyEndpoint,
    });
    return <ModelSettingsModal modelConfig={config} setModelConfig={setConfig} skipInitialFetch onSave={onSave} />;
  }

  let renderer: ReactTestRenderer | undefined;
  try {
    await act(async () => { renderer = create(<Settings />); });
    const select = () => renderer!.root.findByType(ProviderSelect).props;
    const button = (label: string) => renderer!.root.findAllByType('button')
      .find(node => node.children.includes(label))!.props;
    expect(select().value).toBe('custom-openai-responses');

    await act(async () => select().onValueChange('custom-openai'));
    await act(async () => button('测试连接').onClick());
    expect(invoke).toHaveBeenCalledWith('api_test_custom_openai_connection', {
      endpoint: legacyEndpoint,
      model: 'server-model',
      apiKey: null,
      protocol: 'chat-completions',
    });

    await act(async () => select().onValueChange('custom-openai-responses'));
    const endpointInput = renderer!.root.findAllByType('input').find(node => node.props.id === 'custom-endpoint')!;
    await act(async () => endpointInput.props.onChange({ target: { value: endpoint } }));
    expect(select().value).toBe('custom-openai-responses');
    await act(async () => button('保存').onClick());
    expect(invoke).toHaveBeenCalledWith('api_save_custom_openai_config', {
      endpoint,
      model: 'server-model',
      apiKey: null,
      maxTokens: null,
      temperature: null,
      topP: null,
      protocol: 'responses',
    });
    expect(onSave.mock.calls[0][0].customOpenAIEndpoint).toBe(`${endpoint}/responses`);
    expect(select().value).toBe('custom-openai-responses');
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    if (previousStorage) Object.defineProperty(globalThis, 'localStorage', previousStorage);
    else Reflect.deleteProperty(globalThis, 'localStorage');
  }
});
