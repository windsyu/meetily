'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, type ReactNode, type MutableRefObject } from 'react';
import type { Transcript, TranscriptDraft, TranscriptUpdate } from '@/types';
import { toast } from 'sonner';
import { transcriptService } from '@/services/transcriptService';
import { recordingService } from '@/services/recordingService';
import { indexedDBService } from '@/services/indexedDBService';

interface TranscriptContextType {
  transcripts: Transcript[];
  drafts: TranscriptDraft[];
  transcriptsRef: MutableRefObject<Transcript[]>;
  addTranscript: (update: TranscriptUpdate) => void;
  copyTranscript: () => void;
  flushBuffer: () => void;
  transcriptContainerRef: React.RefObject<HTMLDivElement>;
  meetingTitle: string;
  setMeetingTitle: (title: string) => void;
  clearTranscripts: () => void;
  currentMeetingId: string | null;
  markMeetingAsSaved: () => Promise<void>;
}

const TranscriptContext = createContext<TranscriptContextType | undefined>(undefined);
const MEETING_ID_KEY = 'indexeddb_current_meeting_id';

export function TranscriptProvider({ children }: { children: ReactNode }) {
  const [transcripts, setTranscripts] = useState<Transcript[]>([]);
  const [drafts, setDrafts] = useState<TranscriptDraft[]>([]);
  const [meetingTitle, setMeetingTitle] = useState('+ 新通话');
  const [currentMeetingId, setCurrentMeetingId] = useState<string | null>(null);
  const transcriptsRef = useRef<Transcript[]>([]);
  const recordingIdRef = useRef<string | null>(null);
  const meetingIdRef = useRef<string | null>(null);
  const transcriptContainerRef = useRef<HTMLDivElement>(null);
  const isUserAtBottomRef = useRef(true);
  const flushRef = useRef<(() => void) | null>(null);
  const onFinalRef = useRef<((update: TranscriptUpdate) => void) | null>(null);
  const recoveryWritesRef = useRef<Promise<void>>(Promise.resolve());

  const replaceTranscripts = useCallback((next: Transcript[]) => {
    transcriptsRef.current = next;
    setTranscripts(next);
  }, []);

  useEffect(() => {
    const container = transcriptContainerRef.current;
    if (!container) return;
    const handleScroll = () => {
      const { scrollTop, scrollHeight, clientHeight } = container;
      isUserAtBottomRef.current = scrollTop + clientHeight >= scrollHeight - 10;
    };
    container.addEventListener('scroll', handleScroll);
    return () => container.removeEventListener('scroll', handleScroll);
  }, []);

  useEffect(() => {
    if (!isUserAtBottomRef.current) return;
    const timer = setTimeout(() => {
      const container = transcriptContainerRef.current;
      if (container && isUserAtBottomRef.current) {
        container.scrollTo({ top: container.scrollHeight, behavior: 'smooth' });
      }
    }, drafts.length ? 0 : 150);
    return () => clearTimeout(timer);
  }, [transcripts, drafts]);

  useEffect(() => {
    let disposed = false;
    let observedLifecycleEvent = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const unlisten: (() => void)[] = [];
    const buffer: Transcript[] = [];
    const receivedSequences = new Set<number>();
    const finalizedDrafts = new Set<string>();

    const mergeFinals = (incoming: Transcript[]) => {
      if (!incoming.length) return;
      const existing = transcriptsRef.current;
      const sequences = new Set(existing.map(transcript => transcript.sequence_id));
      const additions = incoming.filter(transcript => !sequences.has(transcript.sequence_id));
      if (additions.length) {
        replaceTranscripts([...existing, ...additions].sort((left, right) => (
          (left.chunk_start_time ?? 0) - (right.chunk_start_time ?? 0)
          || (left.sequence_id ?? 0) - (right.sequence_id ?? 0)
        )));
      }
    };

    const flush = () => {
      clearTimeout(timer);
      timer = undefined;
      mergeFinals(buffer.splice(0));
    };
    flushRef.current = flush;

    const openSession = (recordingId: string, restoring: boolean) => {
      if (!recordingId || recordingIdRef.current === recordingId) return;
      recordingIdRef.current = recordingId;
      const meetingId = `meeting-${recordingId}`;
      meetingIdRef.current = meetingId;
      setCurrentMeetingId(meetingId);
      clearTimeout(timer);
      timer = undefined;
      buffer.length = 0;
      receivedSequences.clear();
      finalizedDrafts.clear();
      isUserAtBottomRef.current = true;
      replaceTranscripts([]);
      setDrafts([]);

      recoveryWritesRef.current = (async () => {
        sessionStorage.setItem(MEETING_ID_KEY, meetingId);
        const [name, folderPath] = await Promise.all([
          recordingService.getRecordingMeetingName(),
          recordingService.getMeetingFolderPath().catch(() => null),
        ]);
        const now = Date.now();
        const title = name || `会议 ${new Date(now).toISOString().slice(0, 19).replace('T', '_').replace(/:/g, '-')}`;
        if (!disposed && recordingIdRef.current === recordingId) setMeetingTitle(title);
        const existing = restoring ? await indexedDBService.getMeetingMetadata(meetingId) : null;
        if (!existing) {
          await indexedDBService.saveMeetingMetadata({
            meetingId, title, startTime: now, lastUpdated: now, transcriptCount: 0,
            savedToSQLite: false, folderPath: folderPath ?? undefined,
          });
        }
      })().catch(error => console.warn('Failed to initialize transcript recovery:', error));
    };

    const acceptFinal = (update: TranscriptUpdate) => {
      if (disposed || !recordingIdRef.current || update.is_partial
        || (update.recording_id && update.recording_id !== recordingIdRef.current)
        || receivedSequences.has(update.sequence_id)) return;

      const draftId = update.draft_id;
      if (draftId && finalizedDrafts.has(draftId)) return;
      receivedSequences.add(update.sequence_id);
      if (draftId) finalizedDrafts.add(draftId);
      buffer.push({ ...update, id: draftId ? `bailian-${draftId}` : `seg_${update.sequence_id}` });

      if (draftId) {
        flush();
        setDrafts(previous => previous.filter(draft => draft.id !== draftId));
      } else {
        if (timer) clearTimeout(timer);
        timer = setTimeout(flush, 10);
      }

      const meetingId = meetingIdRef.current;
      if (meetingId) {
        recoveryWritesRef.current = recoveryWritesRef.current.then(() => indexedDBService.saveTranscript(meetingId, update))
          .catch(error => console.warn('Transcript recovery save failed:', error));
      }
    };
    onFinalRef.current = acceptFinal;

    const register = async (registration: Promise<() => void>) => {
      try {
        const cleanup = await registration;
        if (disposed) cleanup();
        else unlisten.push(cleanup);
      } catch (error) {
        console.error('Failed to subscribe to transcript events:', error);
      }
    };

    Promise.all([
      register(recordingService.onRecordingStarted(({ recording_id }) => {
        if (disposed) return;
        observedLifecycleEvent = true;
        openSession(recording_id, false);
      })),
      register(recordingService.onRecordingStopped(({ folder_path, recording_id }) => {
        if (disposed || (recording_id && recordingIdRef.current && recording_id !== recordingIdRef.current)) return;
        observedLifecycleEvent = true;
        recordingIdRef.current = null;
        flush();
        setDrafts([]);
        const meetingId = meetingIdRef.current;
        if (meetingId && folder_path) {
          recoveryWritesRef.current = recoveryWritesRef.current.then(async () => {
            const metadata = await indexedDBService.getMeetingMetadata(meetingId);
            if (metadata) await indexedDBService.saveMeetingMetadata({ ...metadata, folderPath: folder_path });
          }).catch(error => console.warn('Failed to save the recovery folder:', error));
        }
      })),
      register(transcriptService.onTranscriptUpdate(acceptFinal)),
      register(transcriptService.onTranscriptDraftUpdate(update => {
        if (disposed || update.recording_id !== recordingIdRef.current) return;
        if (update.status === 'clear') {
          setDrafts(previous => previous.length ? [] : previous);
        } else if (!finalizedDrafts.has(update.draft_id)) {
          const { draft_id, text } = update;
          setDrafts(previous => {
            const existing = previous.find(draft => draft.id === draft_id);
            return existing
              ? (existing.text === text ? previous : previous.map(draft => draft.id === draft_id ? { ...draft, text } : draft))
              : [...previous, { id: draft_id, text }];
          });
        }
      })),
    ]).then(async () => {
      if (observedLifecycleEvent || disposed) return;
      const { is_recording, recording_id } = await recordingService.getRecordingState();
      if (observedLifecycleEvent || disposed || !is_recording || !recording_id) return;
      openSession(recording_id, true);
      const history = await transcriptService.getTranscriptHistory();
      if (disposed || recordingIdRef.current !== recording_id) return;
      const restored = history.map(({ display_time, ...segment }) => ({
        ...segment, timestamp: display_time, chunk_start_time: segment.audio_start_time, is_partial: false,
      }));
      for (const segment of restored) {
        if (segment.sequence_id !== undefined) receivedSequences.add(segment.sequence_id);
      }
      mergeFinals(restored);
    }).catch(error => console.warn('Failed to recover the active transcript:', error));

    return () => {
      disposed = true;
      recordingIdRef.current = null;
      clearTimeout(timer);
      for (const cleanup of unlisten) cleanup();
      flushRef.current = null;
      onFinalRef.current = null;
    };
  }, [replaceTranscripts]);

  const addTranscript = useCallback((update: TranscriptUpdate) => onFinalRef.current?.(update), []);
  const flushBuffer = useCallback(() => flushRef.current?.(), []);

  const copyTranscript = useCallback(() => {
    const formatTime = (seconds: number | undefined): string => {
      if (seconds === undefined) return '[--:--]';
      const totalSecs = Math.floor(seconds);
      const mins = Math.floor(totalSecs / 60);
      const secs = totalSecs % 60;
      return `[${mins.toString().padStart(2, '0')}:${secs.toString().padStart(2, '0')}]`;
    };
    const fullTranscript = transcripts.map(transcript => `${formatTime(transcript.audio_start_time)} ${transcript.text}`).join('\n');
    navigator.clipboard.writeText(fullTranscript);
    toast.success('转写内容已复制到剪贴板');
  }, [transcripts]);

  const clearTranscripts = useCallback(() => {
    if (recordingIdRef.current) return;
    replaceTranscripts([]);
    setDrafts([]);
  }, [replaceTranscripts]);

  const markMeetingAsSaved = useCallback(async () => {
    const meetingId = meetingIdRef.current ?? sessionStorage.getItem(MEETING_ID_KEY);
    if (!meetingId) return;
    try {
      await recoveryWritesRef.current;
      await indexedDBService.markMeetingSaved(meetingId);
      if (meetingIdRef.current === meetingId) {
        meetingIdRef.current = null;
        setCurrentMeetingId(null);
      }
      if (sessionStorage.getItem(MEETING_ID_KEY) === meetingId) sessionStorage.removeItem(MEETING_ID_KEY);
    } catch (error) {
      console.error('Failed to mark the meeting saved:', error);
    }
  }, []);

  return (
    <TranscriptContext.Provider value={{
      transcripts, drafts, transcriptsRef, addTranscript, copyTranscript, flushBuffer,
      transcriptContainerRef, meetingTitle, setMeetingTitle, clearTranscripts, currentMeetingId, markMeetingAsSaved,
    }}>
      {children}
    </TranscriptContext.Provider>
  );
}

export function useTranscripts() {
  const context = useContext(TranscriptContext);
  if (context === undefined) {
    throw new Error('useTranscripts must be used within a TranscriptProvider');
  }
  return context;
}
