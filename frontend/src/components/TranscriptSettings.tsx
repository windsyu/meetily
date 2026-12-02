import { useEffect, useId, useState, type FormEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { getProviderCommands } from '@/lib/transcription-model-readiness';
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from './ui/select';
import { Input } from './ui/input';
import { Button } from './ui/button';
import { Label } from './ui/label';
import { ModelManager } from './WhisperModelManager';
import { ParakeetModelManager } from './ParakeetModelManager';

export interface TranscriptModelProps {
  provider: string;
  model: string;
  apiKey?: string | null;
  workspaceId?: string;
  hasApiKey?: boolean;
}

export interface TranscriptSettingsProps {
  transcriptModelConfig: TranscriptModelProps;
  setTranscriptModelConfig: (config: TranscriptModelProps) => void;
  onModelSelect?: () => void;
}

const CLOUD_OPTION = 'cloud';
const GROQ_DEFAULT = { provider: 'groq', model: 'whisper-large-v3', apiKey: '' };
const BAILIAN_PROVIDER = 'dashscope';
const BAILIAN_MODEL = 'qwen-audio-3.1-asr-flash-streaming';

export function TranscriptSettings({
  transcriptModelConfig,
  setTranscriptModelConfig,
  onModelSelect,
}: TranscriptSettingsProps) {
  const { provider, model, workspaceId, hasApiKey } = transcriptModelConfig;
  const configuredChoice = provider === BAILIAN_PROVIDER || getProviderCommands(provider) ? provider : CLOUD_OPTION;
  const [choice, setChoice] = useState(configuredChoice);
  const [cloud, setCloud] = useState(
    configuredChoice === CLOUD_OPTION ? { provider, model, apiKey: '' } : GROQ_DEFAULT,
  );
  const [workspace, setWorkspace] = useState(workspaceId ?? '');
  const [bailianKey, setBailianKey] = useState('');
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState('');
  const formId = useId();
  const isBailian = choice === BAILIAN_PROVIDER;
  const canReuseBailianKey = provider === BAILIAN_PROVIDER && hasApiKey && workspace.trim() === workspaceId;

  useEffect(() => {
    setChoice(configuredChoice);
    if (configuredChoice === CLOUD_OPTION) {
      setCloud({ provider, model, apiKey: '' });
    } else if (configuredChoice === BAILIAN_PROVIDER) {
      setWorkspace(workspaceId ?? '');
      setBailianKey('');
    }
  }, [configuredChoice, provider, model, workspaceId]);

  const selectLocalModel = (localProvider: string, localModel: string) => {
    setTranscriptModelConfig({ provider: localProvider, model: localModel });
    onModelSelect?.();
  };

  const saveCloudConfig = async (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const provider = isBailian ? BAILIAN_PROVIDER : cloud.provider.trim();
    const model = isBailian ? BAILIAN_MODEL : cloud.model.trim();
    const workspaceId = workspace.trim();
    if (saving || !provider || !model || (isBailian && !workspaceId)) return;

    setError('');
    setSaving(true);
    try {
      await invoke('api_save_transcript_config', {
        provider,
        model,
        apiKey: (isBailian ? bailianKey : cloud.apiKey).trim() || null,
        ...(isBailian ? { workspaceId } : {}),
      });
      if (isBailian) {
        setBailianKey('');
        setWorkspace(workspaceId);
        setTranscriptModelConfig({ provider, model, workspaceId, hasApiKey: true });
      } else {
        setCloud({ provider, model, apiKey: '' });
        setTranscriptModelConfig({ provider, model });
      }
      toast.success('已保存转录设置');
      onModelSelect?.();
    } catch (error) {
      setError(typeof error === 'string' ? error : '无法保存转录设置。');
    } finally {
      setSaving(false);
    }
  };

  return (
    <div className="space-y-4 pb-6">
      <div className="space-y-2">
        <Label htmlFor={`${formId}-provider-choice`}>转录模型</Label>
        <Select
          value={choice}
          disabled={saving}
          onValueChange={(value) => {
            setChoice(value);
            setError('');
            setCloud(previous => ({ ...previous, apiKey: '' }));
            setBailianKey('');
          }}
        >
          <SelectTrigger id={`${formId}-provider-choice`}>
            <SelectValue placeholder="选择服务提供商" />
          </SelectTrigger>
          <SelectContent>
            <SelectItem value="parakeet">Parakeet</SelectItem>
            <SelectItem value="localWhisper">本地 Whisper</SelectItem>
            <SelectItem value={CLOUD_OPTION}>云端转录（Groq）</SelectItem>
            <SelectItem value={BAILIAN_PROVIDER}>云端转录（阿里云百炼）</SelectItem>
          </SelectContent>
        </Select>
      </div>

      {choice === 'localWhisper' && (
        <ModelManager
          selectedModel={provider === choice ? model : undefined}
          onModelSelect={(name) => selectLocalModel(choice, name)}
          autoSave
        />
      )}

      {choice === 'parakeet' && (
        <ParakeetModelManager
          selectedModel={provider === choice ? model : undefined}
          onModelSelect={(name) => selectLocalModel(choice, name)}
          autoSave
        />
      )}

      {(choice === CLOUD_OPTION || isBailian) && (
        <form className="space-y-4" onSubmit={saveCloudConfig}>
          <p className="text-sm text-gray-600">
            录音中检测到的语音（来自麦克风及正在录制的系统音频）会发送给已配置的云端服务进行转录。
            多语言混合的会议可在语言设置中选择「自动检测」。
          </p>
          {isBailian ? (
            <div className="space-y-2">
              <Label htmlFor={`${formId}-workspace`}>Workspace ID（华北 2 · 北京）</Label>
              <Input
                id={`${formId}-workspace`}
                value={workspace}
                disabled={saving}
                onChange={(event) => setWorkspace(event.target.value)}
                required
              />
            </div>
          ) : (
            <div className="space-y-2">
              <Label htmlFor={`${formId}-provider`}>服务商 ID</Label>
              <Input
                id={`${formId}-provider`}
                value={cloud.provider}
                disabled={saving}
                onChange={(event) => setCloud({ ...cloud, provider: event.target.value, apiKey: '' })}
                required
              />
            </div>
          )}
          <div className="space-y-2">
            <Label htmlFor={`${formId}-model`}>模型 ID</Label>
            <Input
              id={`${formId}-model`}
              value={isBailian ? BAILIAN_MODEL : cloud.model}
              disabled={saving}
              readOnly={isBailian}
              onChange={(event) => setCloud({ ...cloud, model: event.target.value })}
              required
            />
          </div>
          <div className="space-y-2">
            <Label htmlFor={`${formId}-api-key`}>API 密钥</Label>
            <Input
              id={`${formId}-api-key`}
              type="password"
              autoComplete="off"
              placeholder={isBailian && !canReuseBailianKey ? '填写工作空间对应的 API Key' : '留空以保留已保存的密钥'}
              value={isBailian ? bailianKey : cloud.apiKey}
              disabled={saving}
              onChange={(event) => isBailian
                ? setBailianKey(event.target.value)
                : setCloud({ ...cloud, apiKey: event.target.value })}
            />
            {canReuseBailianKey && isBailian && <p className="text-sm text-gray-600">密钥已配置</p>}
          </div>
          {error && <p className="text-sm text-red-600" role="alert">{error}</p>}
          <Button type="submit" disabled={saving || (isBailian ? !workspace.trim() : !cloud.provider.trim() || !cloud.model.trim())}>
            {saving ? '正在保存…' : '保存转录设置'}
          </Button>
        </form>
      )}
    </div>
  );
}
