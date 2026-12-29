// @vitest-environment jsdom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { CompanionSuitesPanel } from "./CompanionSuitesPanel";
import type { CompanionSuiteStatus, DevicesPage } from "../lib/tauri";

const mocks = vi.hoisted(() => ({
  devicesCompanionSuiteAction: vi.fn(),
  companionSuitesCheck: vi.fn(),
  companionSuiteUpgrade: vi.fn(),
  companionSuitesList: vi.fn(),
}));

vi.mock("../lib/tauri", () => ({
  devicesCompanionSuiteAction: mocks.devicesCompanionSuiteAction,
  companionSuitesCheck: mocks.companionSuitesCheck,
  companionSuiteUpgrade: mocks.companionSuiteUpgrade,
  companionSuitesList: mocks.companionSuitesList,
}));

vi.mock("react-i18next", () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}));

vi.mock("sonner", () => ({
  toast: { success: vi.fn(), error: vi.fn(), warning: vi.fn(), info: vi.fn() },
}));

const sampleSuites: CompanionSuiteStatus[] = [
  {
    id: "lark_cli",
    display_name: "飞书 lark-cli",
    cli_name: "lark-cli",
    cli_installed: true,
    cli_path: "/home/john/.local/bin/lark-cli",
    cli_version: "1.0.97",
    latest_cli_version: "1.0.102",
    cli_update_available: true,
    skill_names: ["lark-base", "lark-shared"],
    skill_version: "1.0.97",
    latest_skill_version: "1.0.102",
    skill_update_available: true,
    source_summary: "lark-cli 内置技能 + @larksuite/cli",
    checked_at: 1700000000,
    check_error: null,
  },
  {
    id: "agently_mail",
    display_name: "QQ Agent 邮箱",
    cli_name: "agently-cli",
    cli_installed: true,
    cli_path: "/home/john/.local/bin/agently-cli",
    cli_version: "1.0.19",
    latest_cli_version: "1.0.19",
    cli_update_available: false,
    skill_names: ["agently-mail"],
    skill_version: null,
    latest_skill_version: null,
    skill_update_available: false,
    source_summary: "agent.qq.com (.well-known) + @tencent-qqmail/agently-cli",
    checked_at: 1700000000,
    check_error: null,
  },
];

const emptyPage: DevicesPage = {
  channel: {
    configured: false,
    url_redacted: null,
    branch: "skills-manager-devices",
    local_device_id: "dev-win",
    local_device_name: "Win",
    online_threshold_secs: 900,
  },
  devices: [],
  instructions: [],
};

describe("CompanionSuitesPanel", () => {
  let host: HTMLDivElement;
  let root: Root;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    host = document.createElement("div");
    document.body.append(host);
    root = createRoot(host);
  });

  afterEach(async () => {
    await act(async () => root.unmount());
    host.remove();
    vi.unstubAllGlobals();
  });

  it("renders nothing when no companion suites are detected", async () => {
    await act(async () =>
      root.render(<CompanionSuitesPanel mode="local" suites={[]} />)
    );
    expect(host.querySelector('[data-testid="companion-suites-panel"]')).toBeNull();
  });

  it("runs remote check-all and sync-upgrade via direct action and displays summary banner", async () => {
    const upgradedStatus: CompanionSuiteStatus = {
      ...sampleSuites[0],
      cli_version: "1.0.102",
      cli_update_available: false,
      skill_version: "1.0.102",
      skill_update_available: false,
    };
    mocks.devicesCompanionSuiteAction
      .mockResolvedValueOnce({
        page: emptyPage,
        suites: sampleSuites,
        upgrade_result: null,
      })
      .mockResolvedValueOnce({
        page: emptyPage,
        suites: [upgradedStatus, sampleSuites[1]],
        upgrade_result: {
          suite_id: "lark_cli",
          cli_before: "1.0.97",
          cli_after: "1.0.102",
          cli_upgraded: true,
          skills_updated: ["lark-base"],
          skills_unchanged: ["lark-shared"],
          skills_added: [],
          warnings: [],
          status: upgradedStatus,
        },
      });

    const onRemotePageUpdated = vi.fn();

    await act(async () =>
      root.render(
        <CompanionSuitesPanel
          mode="remote"
          deviceId="dev-e470c"
          deviceName="E470C"
          directEnabled
          suites={sampleSuites}
          onRemotePageUpdated={onRemotePageUpdated}
        />
      )
    );

    expect(
      host.querySelector('[data-testid="companion-suites-updates-badge"]')
    ).not.toBeNull();
    expect(
      host.querySelector('[data-testid="companion-suite-card-lark_cli"]')?.textContent
    ).toContain("1.0.97 → 1.0.102");

    await act(async () => {
      host
        .querySelector<HTMLButtonElement>('[data-testid="companion-suites-check-all"]')
        ?.click();
    });
    expect(mocks.devicesCompanionSuiteAction).toHaveBeenCalledWith("dev-e470c", {
      op: "check",
      suite_id: null,
    });

    await act(async () => {
      host
        .querySelector<HTMLButtonElement>('[data-testid="companion-suite-upgrade-lark_cli"]')
        ?.click();
    });
    expect(mocks.devicesCompanionSuiteAction).toHaveBeenCalledWith("dev-e470c", {
      op: "upgrade",
      suite_id: "lark_cli",
    });
    expect(onRemotePageUpdated).toHaveBeenCalledTimes(2);
    expect(
      host.querySelector('[data-testid="companion-suites-upgrade-summary"]')
    ).not.toBeNull();
  });

  it("disables remote buttons when direct connection is not configured", async () => {
    await act(async () =>
      root.render(
        <CompanionSuitesPanel
          mode="remote"
          deviceId="dev-e470c"
          directEnabled={false}
          suites={sampleSuites}
        />
      )
    );

    expect(
      host.querySelector<HTMLButtonElement>('[data-testid="companion-suites-check-all"]')
        ?.disabled
    ).toBe(true);
    expect(
      host.querySelector<HTMLButtonElement>(
        '[data-testid="companion-suite-upgrade-lark_cli"]'
      )?.disabled
    ).toBe(true);
  });
});
