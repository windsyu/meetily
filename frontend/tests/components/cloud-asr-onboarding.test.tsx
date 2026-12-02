import React from 'react';
import { afterAll, afterEach, expect, mock, test } from 'bun:test';
import { act, create, type ReactTestRenderer } from 'react-test-renderer';

const originals = await Promise.all([
  '@tauri-apps/plugin-os',
  '../../src/contexts/OnboardingContext',
  '../../src/components/ui/tooltip',
].map(async path => [path, { ...await import(path) }] as const));

let currentPlatform = 'macos';
const goNext = mock(() => {});
const goToStep = mock((_step: number) => {});
mock.module('@tauri-apps/plugin-os', () => ({ platform: () => currentPlatform }));
mock.module('../../src/contexts/OnboardingContext', () => ({
  useOnboarding: () => ({ goNext, goToStep }),
}));
const TooltipPart = ({ children }: React.PropsWithChildren) => <>{children}</>;
mock.module('../../src/components/ui/tooltip', () => ({
  Tooltip: TooltipPart, TooltipTrigger: TooltipPart, TooltipContent: TooltipPart, TooltipProvider: TooltipPart,
}));

const { SetupOverviewStep } = await import('../../src/components/onboarding/steps/SetupOverviewStep');

let renderer: ReactTestRenderer | undefined;
afterEach(async () => {
  if (renderer) await act(async () => renderer!.unmount());
  goNext.mockClear();
  goToStep.mockClear();
});
afterAll(() => {
  for (const [path, exports] of originals) mock.module(path, () => exports);
});

const skipLabel = '跳过本地转录模型下载';

test('Mac setup can go directly to permissions without downloading a local model', async () => {
  currentPlatform = 'macos';
  await act(async () => { renderer = create(<SetupOverviewStep />); });

  const skip = renderer!.root.findAllByType('button').find(button => button.props.children === skipLabel);
  expect(skip).toBeDefined();
  await act(async () => skip!.props.onClick());
  expect(goToStep).toHaveBeenCalledWith(4);
  expect(goNext).not.toHaveBeenCalled();
});

test('the normal download path remains available on Mac and other platforms', async () => {
  for (const platform of ['macos', 'linux']) {
    currentPlatform = platform;
    await act(async () => { renderer = create(<SetupOverviewStep />); });
    const buttons = renderer!.root.findAllByType('button');
    const normal = buttons.find(button => button.props.children === '开始吧');
    await act(async () => normal!.props.onClick());
    expect(buttons.some(button => button.props.children === skipLabel)).toBe(platform === 'macos');
    await act(async () => renderer!.unmount());
    renderer = undefined;
  }
  expect(goNext).toHaveBeenCalledTimes(2);
  expect(goToStep).not.toHaveBeenCalled();
});
