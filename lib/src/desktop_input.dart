import 'dart:async';

import 'package:flutter/material.dart';

import 'rust/api.dart';
import 'rust/gamepad.dart';

enum DesktopInputPreference { auto, forceKeyboard }

enum ActiveDesktopInputSource { keyboard, gamepad }

ActiveDesktopInputSource resolveActiveDesktopInputSource({
  required DesktopInputPreference preference,
  required GamepadStatusKind gamepadKind,
}) {
  if (preference == DesktopInputPreference.forceKeyboard) {
    return ActiveDesktopInputSource.keyboard;
  }
  return gamepadKind == GamepadStatusKind.connected
      ? ActiveDesktopInputSource.gamepad
      : ActiveDesktopInputSource.keyboard;
}

String gameBoyButtonDisplayName(ButtonType button) {
  return switch (button) {
    ButtonType.a => 'A',
    ButtonType.b => 'B',
    ButtonType.start => 'START',
    ButtonType.select => 'SELECT',
    ButtonType.up => '十字鍵 上',
    ButtonType.down => '十字鍵 下',
    ButtonType.left => '十字鍵 左',
    ButtonType.right => '十字鍵 右',
  };
}

class DesktopInputBar extends StatelessWidget {
  const DesktopInputBar({
    super.key,
    required this.gamepadStatus,
    required this.preference,
    required this.activeSource,
    required this.onTogglePreference,
    required this.onOpenSettings,
    required this.onRefreshDevices,
  });

  final GamepadStatus gamepadStatus;
  final DesktopInputPreference preference;
  final ActiveDesktopInputSource activeSource;
  final VoidCallback onTogglePreference;
  final VoidCallback onOpenSettings;
  final VoidCallback onRefreshDevices;

  @override
  Widget build(BuildContext context) {
    final connected = gamepadStatus.kind == GamepadStatusKind.connected;
    final usingGamepad = activeSource == ActiveDesktopInputSource.gamepad;
    final deviceLabel = gamepadStatus.deviceName ?? 'USB 手把';

    final title = switch ((connected, usingGamepad)) {
      (true, true) => 'USB 手把已自動接管：$deviceLabel',
      (true, false) => '已手動切回鍵盤（偵測到 $deviceLabel）',
      (false, _) => '輸入模式：鍵盤（未偵測到 USB 手把）',
    };

    final subtitle = usingGamepad
        ? '已暫停鍵盤遊戲按鍵；拔除手把將自動切回鍵盤'
        : '方向鍵 / WASD・J/Z = A・K/X = B・Enter = Start・Space/Shift = Select';

    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
      decoration: BoxDecoration(
        color: usingGamepad ? const Color(0xFFDFEAD4) : const Color(0xFFE7EDE0),
        borderRadius: BorderRadius.circular(14),
        border: Border.all(
          color: usingGamepad
              ? const Color(0xFF4B7A47)
              : const Color(0xFFB7C5A4),
        ),
      ),
      child: Wrap(
        spacing: 12,
        runSpacing: 8,
        crossAxisAlignment: WrapCrossAlignment.center,
        alignment: WrapAlignment.spaceBetween,
        children: [
          Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                usingGamepad ? Icons.sports_esports : Icons.keyboard,
                color: const Color(0xFF1D402A),
              ),
              const SizedBox(width: 10),
              Flexible(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  mainAxisSize: MainAxisSize.min,
                  children: [
                    Text(
                      title,
                      style: const TextStyle(
                        fontWeight: FontWeight.w700,
                        color: Color(0xFF1D402A),
                      ),
                    ),
                    Text(
                      subtitle,
                      style: const TextStyle(
                        fontSize: 12,
                        color: Color(0xFF3E523F),
                      ),
                    ),
                  ],
                ),
              ),
            ],
          ),
          Wrap(
            spacing: 8,
            runSpacing: 6,
            children: [
              if (connected)
                OutlinedButton(
                  onPressed: onTogglePreference,
                  child: Text(
                    preference == DesktopInputPreference.auto
                        ? '改用鍵盤'
                        : '自動切回手把',
                  ),
                )
              else
                TextButton.icon(
                  onPressed: onRefreshDevices,
                  icon: const Icon(Icons.refresh, size: 18),
                  label: const Text('重新偵測'),
                ),
              FilledButton.tonalIcon(
                onPressed: connected ? onOpenSettings : null,
                icon: const Icon(Icons.tune, size: 18),
                label: const Text('手把按鍵設定'),
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class GamepadSettingsDialog extends StatefulWidget {
  const GamepadSettingsDialog({super.key});

  @override
  State<GamepadSettingsDialog> createState() => _GamepadSettingsDialogState();
}

class _GamepadSettingsDialogState extends State<GamepadSettingsDialog> {
  List<GamepadDeviceInfo> _devices = const <GamepadDeviceInfo>[];
  GamepadProfileInfo? _profile;
  ButtonType? _capturingButton;
  Timer? _captureTimer;
  bool _loading = true;
  String? _message;

  @override
  void initState() {
    super.initState();
    unawaited(_loadDevicesAndProfile());
  }

  @override
  void dispose() {
    _captureTimer?.cancel();
    super.dispose();
  }

  Future<void> _loadDevicesAndProfile() async {
    setState(() {
      _loading = true;
      _message = null;
    });

    try {
      final devices = await detectConnectedGamepads();
      if (!mounted) {
        return;
      }
      if (devices.isEmpty) {
        setState(() {
          _devices = const <GamepadDeviceInfo>[];
          _profile = null;
          _loading = false;
          _message = '目前未偵測到已連線的 USB 手把。';
        });
        return;
      }

      final primary = devices.first;
      final profile = await getGamepadProfile(
        deviceKey: primary.deviceKey,
        deviceName: primary.name,
      );
      if (!mounted) {
        return;
      }
      setState(() {
        _devices = devices;
        _profile = profile;
        _loading = false;
      });
    } on Object catch (error) {
      if (!mounted) {
        return;
      }
      setState(() {
        _loading = false;
        _message = '讀取手把設定失敗：$error';
      });
    }
  }

  Future<void> _startCapture(ButtonType button) async {
    final profile = _profile;
    if (profile == null) {
      return;
    }

    _captureTimer?.cancel();
    await beginGamepadCapture();
    if (!mounted) {
      return;
    }

    setState(() {
      _capturingButton = button;
      _message = '請按下手把上想綁定給「${gameBoyButtonDisplayName(button)}」的按鍵或方向...';
    });

    _captureTimer = Timer.periodic(const Duration(milliseconds: 60), (_) {
      unawaited(_pollCaptureTick(button, profile));
    });
  }

  Future<void> _pollCaptureTick(
    ButtonType button,
    GamepadProfileInfo currentProfile,
  ) async {
    if (_capturingButton != button) {
      return;
    }

    try {
      final captured = await pollGamepadCapture();
      if (!mounted || captured == null || _capturingButton != button) {
        return;
      }

      _captureTimer?.cancel();
      _captureTimer = null;

      final updated = await setGamepadButtonBinding(
        deviceKey: currentProfile.deviceKey,
        deviceName: currentProfile.deviceName,
        button: button,
        bindingId: captured.bindingId,
      );
      if (!mounted) {
        return;
      }

      setState(() {
        _profile = updated;
        _capturingButton = null;
        _message =
            '已將「${gameBoyButtonDisplayName(button)}」綁定為 ${captured.label}並儲存。';
      });
    } on Object catch (error) {
      _captureTimer?.cancel();
      _captureTimer = null;
      if (!mounted) {
        return;
      }
      setState(() {
        _capturingButton = null;
        _message = '儲存綁定失敗：$error';
      });
    }
  }

  void _cancelCapture() {
    _captureTimer?.cancel();
    _captureTimer = null;
    setState(() {
      _capturingButton = null;
      _message = null;
    });
  }

  Future<void> _resetDefaults() async {
    final profile = _profile;
    if (profile == null) {
      return;
    }

    _cancelCapture();
    try {
      final reset = await resetGamepadProfile(
        deviceKey: profile.deviceKey,
        deviceName: profile.deviceName,
      );
      if (!mounted) {
        return;
      }
      setState(() {
        _profile = reset;
        _message = '已恢復此手把的預設按鍵配置。';
      });
    } on Object catch (error) {
      if (!mounted) {
        return;
      }
      setState(() {
        _message = '恢復預設失敗：$error';
      });
    }
  }

  String _deviceSummary(GamepadDeviceInfo device) {
    final vid = device.vendorId;
    final pid = device.productId;
    final usbIds = (vid != null && pid != null)
        ? 'VID 0x${vid.toRadixString(16).padLeft(4, '0').toUpperCase()} / PID 0x${pid.toRadixString(16).padLeft(4, '0').toUpperCase()}'
        : device.deviceKey;
    return '${device.name}（$usbIds・${device.mappingSource}）';
  }

  @override
  Widget build(BuildContext context) {
    final profile = _profile;
    final primaryDevice = _devices.isNotEmpty ? _devices.first : null;

    return AlertDialog(
      title: const Text('USB 手把按鍵設定'),
      content: SizedBox(
        width: 460,
        child: _loading
            ? const Padding(
                padding: EdgeInsets.symmetric(vertical: 24),
                child: Center(child: CircularProgressIndicator()),
              )
            : Column(
                mainAxisSize: MainAxisSize.min,
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (primaryDevice != null) ...[
                    Text(
                      _deviceSummary(primaryDevice),
                      style: const TextStyle(
                        fontWeight: FontWeight.w600,
                        color: Color(0xFF1D402A),
                      ),
                    ),
                    const SizedBox(height: 8),
                  ],
                  if (_message != null) ...[
                    Container(
                      width: double.infinity,
                      padding: const EdgeInsets.all(10),
                      decoration: BoxDecoration(
                        color: const Color(0xFFDFEAD4),
                        borderRadius: BorderRadius.circular(8),
                      ),
                      child: Text(
                        _message ?? '',
                        style: const TextStyle(fontSize: 13),
                      ),
                    ),
                    const SizedBox(height: 10),
                  ],
                  if (profile != null)
                    Flexible(
                      child: SingleChildScrollView(
                        child: Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            for (final entry in profile.bindings)
                              ListTile(
                                dense: true,
                                contentPadding: EdgeInsets.zero,
                                title: Text(
                                  gameBoyButtonDisplayName(entry.button),
                                  style: const TextStyle(
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                                subtitle: Text(entry.label),
                                trailing: _capturingButton == entry.button
                                    ? TextButton(
                                        onPressed: _cancelCapture,
                                        child: const Text('取消'),
                                      )
                                    : OutlinedButton(
                                        onPressed: () =>
                                            _startCapture(entry.button),
                                        child: const Text('重新綁定'),
                                      ),
                              ),
                          ],
                        ),
                      ),
                    ),
                ],
              ),
      ),
      actions: [
        if (profile != null)
          TextButton(onPressed: _resetDefaults, child: const Text('恢復預設')),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(),
          child: const Text('完成'),
        ),
      ],
    );
  }
}
