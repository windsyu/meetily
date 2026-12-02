import { describe, expect, test } from 'bun:test';

import {
  checkLocalRecordingModel,
  getProviderCommands,
  hasDownloadingModel,
} from '../../src/lib/transcription-model-readiness';

describe('transcription model readiness', () => {
  test('uses Whisper commands when Whisper is the configured provider', () => {
    expect(getProviderCommands('localWhisper')).toEqual({
      initialize: 'whisper_init',
      hasAvailableModels: 'whisper_has_available_models',
      getAvailableModels: 'whisper_get_available_models',
    });
  });

  test('uses Parakeet commands when Parakeet is the configured provider', () => {
    expect(getProviderCommands('parakeet')).toEqual({
      initialize: 'parakeet_init',
      hasAvailableModels: 'parakeet_has_available_models',
      getAvailableModels: 'parakeet_get_available_models',
    });
  });

  test('does not silently treat an unsupported provider as Parakeet', () => {
    expect(getProviderCommands('deepgram')).toBeNull();
    expect(getProviderCommands('constructor')).toBeNull();
  });

  test('allows cloud readiness to be checked by the native recording command', async () => {
    const invokeLocal = async () => {
      throw new Error('A cloud provider should not require a local model');
    };
    expect(await checkLocalRecordingModel('groq', invokeLocal)).toBeTrue();
    expect(await checkLocalRecordingModel('dashscope', invokeLocal)).toBeTrue();
    expect(await checkLocalRecordingModel(null, invokeLocal)).toBeTrue();
  });

  test('reports when the selected local model provider has no available models', async () => {
    const invokeLocal = async (command: string) => command === 'parakeet_init';
    expect(await checkLocalRecordingModel('parakeet', invokeLocal)).toBeFalse();
  });

  test('recognizes only active downloads', () => {
    expect(hasDownloadingModel([{ status: 'Available' }])).toBeFalse();
    expect(hasDownloadingModel([{ status: 'Downloading' }])).toBeTrue();
    expect(hasDownloadingModel([{ status: { Downloading: { progress: 0 } } }])).toBeTrue();
    expect(hasDownloadingModel([{ status: { Downloading: { progress: 42 } } }])).toBeTrue();
  });
});
