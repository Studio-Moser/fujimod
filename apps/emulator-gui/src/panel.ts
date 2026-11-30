import type { PhysicalControls } from 'fujimod';
import type { ControlInput } from 'fujimod/emulator';
import { unknownDevicePanelInputIds, type DevicePanel } from '@fujimod/emulator-ui/ui/layout';
import { defaultLayout } from '@fujimod/emulator-ui/ui/default-layout';

/** Hand-arranged panels, by body, shared with the web app. */
const devicePanels = import.meta.glob<DevicePanel>('../../web/devices/*/panel.json', {
  eager: true,
  import: 'default',
});

/**
 * Build the panel from the native session's own input catalog: the body's
 * hand-arranged panel when every input it names is in the session, otherwise
 * the default layout of the supported controls.
 */
export function nativePanel(
  body: string,
  inputs: ControlInput[],
  controls: PhysicalControls,
): DevicePanel {
  const device = devicePanels[`../../web/devices/${body}/panel.json`];
  if (device && unknownDevicePanelInputIds(device, inputs).length === 0) return { ...device, body };
  const layout = defaultLayout(inputs, controls);
  return { ...layout, body };
}
