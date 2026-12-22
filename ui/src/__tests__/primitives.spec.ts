import { describe, expect, it } from 'vitest';
import { mount } from '@vue/test-utils';
import {
  ArchitecturalModal,
  CommandBar,
  ObiPosterPlate,
  PageTabs,
  SignalChainCard,
  SlideOverInspector,
  UiSelect,
  UiTooltip,
} from '@/components/primitives';
import { TooltipProvider } from 'reka-ui';
import { i18n } from '@/i18n';

describe('Phase 0 Architectural Primitives', () => {
  it('ObiPosterPlate renders unobstructed 2:3 poster, 2px hairline, and selection inside Obi-Strip', async () => {
    const wrapper = mount(ObiPosterPlate, {
      global: { plugins: [i18n] },
      props: {
        title: 'Dune: Part Two',
        year: 2024,
        posterUrl: 'https://example.invalid/dune2.jpg',
        status: 'ok',
        versions: [
          { label: '2160p DV', status: 'ok' },
          { label: '1080p', status: 'ok' },
        ],
        selectable: true,
        checked: false,
      },
    });

    const posterZone = wrapper.find('.aspect-\\[2\\/3\\]');
    expect(posterZone.exists()).toBe(true);
    // Never place checkboxes or badges inside the poster image zone
    expect(posterZone.find('button').exists()).toBe(false);
    expect(posterZone.find('input').exists()).toBe(false);

    // Selection indicator lives inside the docked Obi-Strip without nesting a <button> inside role="button"
    expect(wrapper.find('button').exists()).toBe(false);
    expect(wrapper.find('[data-obi-checkbox]').exists()).toBe(true);
    // Year sits on the chip/metadata row below the title so the title gets the full row width
    const metaRow = wrapper.find('[data-obi-meta-row]');
    expect(metaRow.exists()).toBe(true);
    expect(metaRow.text()).toContain('2160p DV');
    expect(metaRow.text()).toContain('2024');
    await wrapper.find('article[role="button"]').trigger('click');
    expect(wrapper.emitted('toggleCheck')).toHaveLength(1);
  });

  it('SignalChainCard displays CF score bar and MediaInfo specs', () => {
    const wrapper = mount(SignalChainCard, {
      global: { plugins: [i18n] },
      props: {
        label: '4K Remux',
        profileName: 'UHD Bluray + Remux (TRaSH)',
        status: 'ok',
        statusLabel: 'Cutoff Met',
        sizeLabel: '78.4 GB',
        specs: '2160p · HEVC 10b · DV HDR10',
        releaseGroup: 'FraMeSToR',
        cfScore: 2450,
        cfCutoff: 1800,
      },
    });

    expect(wrapper.text()).toContain('4K Remux');
    expect(wrapper.text()).toContain('FraMeSToR');
    expect(wrapper.text()).toContain('+2,450');
    expect(wrapper.text()).toContain('1,800');
  });

  it('CommandBar toggles secondary filters cleanly', async () => {
    const wrapper = mount(CommandBar, {
      global: { plugins: [i18n] },
      props: {
        title: 'Movies',
        metrics: [{ label: '418 ITEMS', tone: 'ok' }],
        showSecondaryToggle: true,
        secondaryFilterCount: 2,
      },
      slots: {
        secondary: '<div data-test="secondary-body">Quality Filter</div>',
      },
    });

    expect(wrapper.find('[data-test="secondary-body"]').exists()).toBe(false);
    const toggleBtn = wrapper.find('button');
    await toggleBtn.trigger('click');
    expect(wrapper.find('[data-test="secondary-body"]').exists()).toBe(true);
  });

  it('PageTabs supports WAI-ARIA tablist and keyboard navigation', async () => {
    const wrapper = mount(PageTabs, {
      global: { plugins: [i18n] },
      props: {
        modelValue: 'active',
        tabs: [
          { id: 'active', label: 'Active', count: 3 },
          { id: 'completed', label: 'Completed' },
          { id: 'history', label: 'History' },
        ],
      },
    });

    const tabs = wrapper.findAll('[role="tab"]');
    expect(tabs).toHaveLength(3);
    expect(tabs[0].attributes('aria-selected')).toBe('true');

    await tabs[0].trigger('keydown', { key: 'ArrowRight' });
    expect(wrapper.emitted('update:modelValue')?.[0]).toEqual(['completed']);

    await tabs[0].trigger('keydown', { key: 'End' });
    expect(wrapper.emitted('update:modelValue')?.[1]).toEqual(['history']);
  });

  it('SlideOverInspector emits close on close button and Escape', async () => {
    const wrapper = mount(SlideOverInspector, {
      global: {
        plugins: [i18n],
        stubs: { teleport: true },
      },
      props: {
        open: true,
        title: 'Dune: Part Two',
        mode: 'overlay',
      },
    });

    await wrapper.find('button[aria-label="Close"]').trigger('click');
    expect(wrapper.emitted('close')).toHaveLength(1);

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(wrapper.emitted('close')).toHaveLength(2);
  });

  it('ArchitecturalModal refuses backdrop click and closes only via explicit close or Escape', async () => {
    const wrapper = mount(ArchitecturalModal, {
      global: {
        plugins: [i18n],
        stubs: { teleport: true },
      },
      props: {
        open: true,
        title: 'Confirm Version Policy',
      },
      slots: {
        default: '<p>Modal content</p>',
      },
    });

    await wrapper.find('[data-modal-backdrop]').trigger('click');
    expect(wrapper.emitted('close')).toBeUndefined();
    // Anchored at top by default so switching dynamic tabs/providers grows downward without jumping
    expect(wrapper.find('[role="dialog"]').classes()).toContain('items-start');

    await wrapper.find('button[aria-label="Close"]').trigger('click');
    expect(wrapper.emitted('close')).toHaveLength(1);

    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }));
    expect(wrapper.emitted('close')).toHaveLength(2);
  });

  it('ArchitecturalModal traps Tab focus inside the dialog and restores trigger focus on close', async () => {
    const trigger = document.createElement('button');
    trigger.textContent = 'Open dialog';
    document.body.appendChild(trigger);
    trigger.focus();

    const wrapper = mount(ArchitecturalModal, {
      attachTo: document.body,
      global: {
        plugins: [i18n],
        stubs: { teleport: true },
      },
      props: {
        open: true,
        title: 'Focus Trap Check',
      },
      slots: {
        default: '<button type="button" data-test="confirm">Confirm</button>',
      },
    });

    await wrapper.vm.$nextTick();
    const closeBtn = wrapper.find('button[aria-label="Close"]').element as HTMLElement;
    const confirmBtn = wrapper.find('[data-test="confirm"]').element as HTMLElement;

    expect(document.activeElement).toBe(closeBtn);

    // Shift+Tab from first element wraps to last
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', shiftKey: true, cancelable: true }));
    expect(document.activeElement).toBe(confirmBtn);

    // Tab from last element wraps back to first
    document.dispatchEvent(new KeyboardEvent('keydown', { key: 'Tab', cancelable: true }));
    expect(document.activeElement).toBe(closeBtn);

    // Closing restores focus to the trigger
    await wrapper.setProps({ open: false });
    expect(document.activeElement).toBe(trigger);

    wrapper.unmount();
    trigger.remove();
  });

  it('UiSelect renders reka-ui trigger with empty-string option label and UiTooltip wraps trigger cleanly', () => {
    const selectWrapper = mount(UiSelect, {
      props: {
        modelValue: '',
        ariaLabel: 'Filter by type',
        options: [
          { value: '', label: 'All types' },
          { value: 'movie', label: 'Movies' },
        ],
      },
    });
    const trigger = selectWrapper.find('[data-ui-select-trigger]');
    expect(trigger.exists()).toBe(true);
    expect(trigger.attributes('aria-label')).toBe('Filter by type');
    expect(trigger.text()).toContain('All types');

    const tooltipWrapper = mount(
      {
        components: { TooltipProvider, UiTooltip },
        template:
          '<TooltipProvider><UiTooltip label="Movies"><button type="button" data-test="rail-btn">M</button></UiTooltip></TooltipProvider>',
      },
    );
    expect(tooltipWrapper.find('[data-test="rail-btn"]').exists()).toBe(true);
  });
});
