import React from 'react';
import { expect, mock, spyOn, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';
import type { TranscriptUpdate } from '../../src/types';
import { recordingService } from '../../src/services/recordingService';
import { transcriptService } from '../../src/services/transcriptService';
import { indexedDBService } from '../../src/services/indexedDBService';

import { TranscriptProvider, useTranscripts } from '../../src/contexts/TranscriptContext';

const finalUpdate: TranscriptUpdate = {
  text: '确认 API gateway。', timestamp: '15:03:00', source: 'Audio', sequence_id: 10,
  chunk_start_time: 12.5, is_partial: false, confidence: 0.85,
  audio_start_time: 12.5, audio_end_time: 14, duration: 1.5,
  recording_id: 'first-recording', draft_id: 'task-1:1',
};

test('updates a draft in place and caches only the final once, even on stop', async () => {
  const listeners = new Map<string, (payload: any) => void>();
  const bind = (name: string) => async (handler: (payload: any) => void) => {
    listeners.set(name, handler);
    return () => { listeners.delete(name); };
  };
  const saveTranscript = mock(async (_meetingId: string, _update: TranscriptUpdate) => {});
  const spies = [
    spyOn(recordingService, 'onRecordingStarted').mockImplementation(bind('start')),
    spyOn(recordingService, 'onRecordingStopped').mockImplementation(bind('stop')),
    spyOn(recordingService, 'getRecordingState').mockResolvedValue({
      is_recording: false, is_paused: false, is_active: false, recording_duration: null, active_duration: null,
    }),
    spyOn(recordingService, 'getRecordingMeetingName').mockResolvedValue('Synthetic meeting'),
    spyOn(recordingService, 'getMeetingFolderPath').mockResolvedValue(null),
    spyOn(transcriptService, 'onTranscriptUpdate').mockImplementation(bind('final')),
    spyOn(transcriptService, 'onTranscriptDraftUpdate').mockImplementation(bind('draft')),
    spyOn(indexedDBService, 'saveMeetingMetadata').mockResolvedValue(),
    spyOn(indexedDBService, 'getMeetingMetadata').mockResolvedValue(null),
    spyOn(indexedDBService, 'saveTranscript').mockImplementation(saveTranscript),
  ];
  const storage = Object.getOwnPropertyDescriptor(globalThis, 'sessionStorage');
  Object.defineProperty(globalThis, 'sessionStorage', {
    configurable: true, value: { setItem() {}, getItem: () => null, removeItem() {} },
  });
  let context: ReturnType<typeof useTranscripts>;
  function Probe() {
    context = useTranscripts();
    return null;
  }
  let renderer: ReactTestRenderer | undefined;
  const dispatch = (event: string, payload: object) => act(async () => listeners.get(event)!(payload));
  const draft = { status: 'updated', recording_id: 'first-recording', draft_id: 'task-1:1' };
  try {
    await act(async () => { renderer = create(<TranscriptProvider><Probe /></TranscriptProvider>); });
    await dispatch('start', { recording_id: 'first-recording' });
    await dispatch('draft', { ...draft, text: '确认' });
    await dispatch('draft', { ...draft, text: '确认 API' });
    expect(context!.drafts).toEqual([{ id: 'task-1:1', text: '确认 API' }]);
    expect(context!.transcripts).toEqual([]);
    expect(saveTranscript).not.toHaveBeenCalled();

    await dispatch('final', finalUpdate);
    await dispatch('final', { ...finalUpdate, sequence_id: 11 });
    await dispatch('draft', { ...draft, text: '确认迟到的临时字幕' });
    await dispatch('stop', {});
    expect(context!.drafts).toEqual([]);
    expect(context!.transcripts).toHaveLength(1);
    expect(context!.transcripts[0]).toMatchObject({
      text: finalUpdate.text, audio_start_time: 12.5, audio_end_time: 14,
    });
    expect(saveTranscript).toHaveBeenCalledTimes(1);
    expect(saveTranscript.mock.calls[0][1]).toEqual(finalUpdate);

    await dispatch('start', { recording_id: 'second-recording' });
    await dispatch('stop', { recording_id: 'first-recording' });
    await dispatch('draft', { ...draft, text: '上一场的迟到文本' });
    await dispatch('final', finalUpdate);
    expect(context!.drafts).toEqual([]);
    expect(context!.transcripts).toEqual([]);
    expect(saveTranscript).toHaveBeenCalledTimes(1);
    await dispatch('draft', { ...draft, recording_id: 'second-recording', text: '测试' });
    expect(context!.drafts).toEqual([{ id: 'task-1:1', text: '测试' }]);
    await dispatch('draft', { status: 'clear', recording_id: 'second-recording' });
    expect(context!.drafts).toEqual([]);
  } finally {
    if (renderer) await act(async () => renderer!.unmount());
    for (const spy of spies) spy.mockRestore();
    if (storage) Object.defineProperty(globalThis, 'sessionStorage', storage);
    else Reflect.deleteProperty(globalThis, 'sessionStorage');
  }
});
