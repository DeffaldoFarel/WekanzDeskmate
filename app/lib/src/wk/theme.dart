import 'package:material_ui/material_ui.dart';

/// Wekanz Design System tokens for Flutter.
///
/// Source of truth: `E:\MyApps\0_Design\Wekanz Design System\tokens.css`
/// (shadcn `base-lyra`, greyscale, square corners, 1px hairlines, no
/// shadows, Inter + Geist Mono). The Win32 host window uses the same values
/// (see `docs/adr/0006-host-ui-design-system.md` and `crates/deskmate-host/src/ui.rs`).
///
/// Only [destructive] carries a hue; the sidebar tokens are not used by this app.
@immutable
class WkColors extends ThemeExtension<WkColors> {
  const WkColors({
    required this.background,
    required this.foreground,
    required this.card,
    required this.cardForeground,
    required this.popover,
    required this.popoverForeground,
    required this.primary,
    required this.primaryForeground,
    required this.secondary,
    required this.secondaryForeground,
    required this.muted,
    required this.mutedForeground,
    required this.accent,
    required this.accentForeground,
    required this.destructive,
    required this.border,
    required this.input,
    required this.ring,
    required this.cardRing,
    required this.isDark,
  });

  final Color background;
  final Color foreground;
  final Color card;
  final Color cardForeground;
  final Color popover;
  final Color popoverForeground;
  final Color primary;
  final Color primaryForeground;
  final Color secondary;
  final Color secondaryForeground;
  final Color muted;
  final Color mutedForeground;
  final Color accent;
  final Color accentForeground;
  final Color destructive;
  final Color border;
  final Color input;
  final Color ring;

  /// `foreground` at 10% over `card` — the 1px ring around a Card.
  final Color cardRing;
  final bool isDark;

  /// Light theme (tokens.css `:root`).
  static const WkColors light = WkColors(
    background: Color(0xFFFFFFFF),
    foreground: Color(0xFF0A0A0A),
    card: Color(0xFFFFFFFF),
    cardForeground: Color(0xFF0A0A0A),
    popover: Color(0xFFFFFFFF),
    popoverForeground: Color(0xFF0A0A0A),
    primary: Color(0xFF171717),
    primaryForeground: Color(0xFFFAFAFA),
    secondary: Color(0xFFF5F5F5),
    secondaryForeground: Color(0xFF171717),
    muted: Color(0xFFF5F5F5),
    mutedForeground: Color(0xFF737373),
    accent: Color(0xFFF5F5F5),
    accentForeground: Color(0xFF171717),
    destructive: Color(0xFFE7000B),
    border: Color(0xFFE5E5E5),
    input: Color(0xFFE5E5E5),
    ring: Color(0xFFA1A1A1),
    cardRing: Color(0xFFE6E6E6),
    isDark: false,
  );

  /// Dark theme (tokens.css `[data-theme="dark"]`, composited like the host).
  static const WkColors dark = WkColors(
    background: Color(0xFF0A0A0A),
    foreground: Color(0xFFFAFAFA),
    card: Color(0xFF171717),
    cardForeground: Color(0xFFFAFAFA),
    popover: Color(0xFF171717),
    popoverForeground: Color(0xFFFAFAFA),
    primary: Color(0xFFE5E5E5),
    primaryForeground: Color(0xFF171717),
    secondary: Color(0xFF262626),
    secondaryForeground: Color(0xFFFAFAFA),
    muted: Color(0xFF262626),
    mutedForeground: Color(0xFFA1A1A1),
    accent: Color(0xFF262626),
    accentForeground: Color(0xFFFAFAFA),
    destructive: Color(0xFFFF6467),
    border: Color(0xFF222222),
    input: Color(0xFF2E2E2E),
    ring: Color(0xFF737373),
    cardRing: Color(0xFF2E2E2E),
    isDark: true,
  );

  /// The palette for the current theme, falling back to light when a widget
  /// is pumped under a plain [MaterialApp] (unit tests).
  static WkColors of(BuildContext context) {
    final ext = Theme.of(context).extension<WkColors>();
    if (ext != null) return ext;
    return Theme.of(context).brightness == Brightness.dark ? dark : light;
  }

  /// `over` at [alpha] over [under] — the CSS `color-mix` casts.
  static Color blend(Color over, Color under, double alpha) =>
      Color.alphaBlend(over.withValues(alpha: alpha), under);

  @override
  WkColors copyWith({
    Color? background,
    Color? foreground,
    Color? card,
    Color? cardForeground,
    Color? popover,
    Color? popoverForeground,
    Color? primary,
    Color? primaryForeground,
    Color? secondary,
    Color? secondaryForeground,
    Color? muted,
    Color? mutedForeground,
    Color? accent,
    Color? accentForeground,
    Color? destructive,
    Color? border,
    Color? input,
    Color? ring,
    Color? cardRing,
    bool? isDark,
  }) {
    return WkColors(
      background: background ?? this.background,
      foreground: foreground ?? this.foreground,
      card: card ?? this.card,
      cardForeground: cardForeground ?? this.cardForeground,
      popover: popover ?? this.popover,
      popoverForeground: popoverForeground ?? this.popoverForeground,
      primary: primary ?? this.primary,
      primaryForeground: primaryForeground ?? this.primaryForeground,
      secondary: secondary ?? this.secondary,
      secondaryForeground: secondaryForeground ?? this.secondaryForeground,
      muted: muted ?? this.muted,
      mutedForeground: mutedForeground ?? this.mutedForeground,
      accent: accent ?? this.accent,
      accentForeground: accentForeground ?? this.accentForeground,
      destructive: destructive ?? this.destructive,
      border: border ?? this.border,
      input: input ?? this.input,
      ring: ring ?? this.ring,
      cardRing: cardRing ?? this.cardRing,
      isDark: isDark ?? this.isDark,
    );
  }

  @override
  WkColors lerp(covariant ThemeExtension<WkColors>? other, double t) {
    if (other is! WkColors) return this;
    Color c(Color a, Color b) => Color.lerp(a, b, t)!;
    return WkColors(
      background: c(background, other.background),
      foreground: c(foreground, other.foreground),
      card: c(card, other.card),
      cardForeground: c(cardForeground, other.cardForeground),
      popover: c(popover, other.popover),
      popoverForeground: c(popoverForeground, other.popoverForeground),
      primary: c(primary, other.primary),
      primaryForeground: c(primaryForeground, other.primaryForeground),
      secondary: c(secondary, other.secondary),
      secondaryForeground: c(secondaryForeground, other.secondaryForeground),
      muted: c(muted, other.muted),
      mutedForeground: c(mutedForeground, other.mutedForeground),
      accent: c(accent, other.accent),
      accentForeground: c(accentForeground, other.accentForeground),
      destructive: c(destructive, other.destructive),
      border: c(border, other.border),
      input: c(input, other.input),
      ring: c(ring, other.ring),
      cardRing: c(cardRing, other.cardRing),
      isDark: t < 0.5 ? isDark : other.isDark,
    );
  }
}

/// Type scale from tokens.css: body 14/2.0 w400, heading 14/2.0 w500,
/// label 12/16 w500, mono-caption 12/16 w400 (Geist Mono).
class WkText {
  static const String sans = 'Inter';
  static const String mono = 'GeistMono';

  static TextStyle body(WkColors c, {Color? color}) => TextStyle(
    fontFamily: sans,
    fontSize: 14,
    height: 2.0,
    fontWeight: FontWeight.w400,
    color: color ?? c.foreground,
  );

  static TextStyle heading(WkColors c, {Color? color}) =>
      body(c, color: color).copyWith(fontWeight: FontWeight.w500);

  static TextStyle label(WkColors c, {Color? color}) => TextStyle(
    fontFamily: sans,
    fontSize: 12,
    height: 16 / 12,
    fontWeight: FontWeight.w500,
    color: color ?? c.foreground,
  );

  static TextStyle monoCaption(WkColors c, {Color? color}) => TextStyle(
    fontFamily: mono,
    fontSize: 12,
    height: 16 / 12,
    fontWeight: FontWeight.w400,
    color: color ?? c.mutedForeground,
  );
}

/// Builds the Material theme wired to the Wekanz tokens.
///
/// Everything stays greyscale; focus rings, 1px hairlines, square corners and
/// no shadows follow the design system README.
ThemeData buildWkTheme(Brightness brightness) {
  final c = brightness == Brightness.dark ? WkColors.dark : WkColors.light;
  final base = ThemeData(
    brightness: brightness,
    useMaterial3: true,
    fontFamily: WkText.sans,
  );

  final scheme = ColorScheme(
    brightness: brightness,
    primary: c.primary,
    onPrimary: c.primaryForeground,
    secondary: c.secondary,
    onSecondary: c.secondaryForeground,
    error: c.destructive,
    onError: c.background,
    surface: c.background,
    onSurface: c.foreground,
    surfaceContainerLowest: c.card,
    surfaceContainerLow: c.card,
    surfaceContainer: c.card,
    surfaceContainerHigh: c.muted,
    surfaceContainerHighest: c.muted,
    outline: c.border,
    outlineVariant: c.border,
    shadow: const Color(0x00000000),
    scrim: const Color(0x00000000),
  );

  final text = base.textTheme.apply(
    fontFamily: WkText.sans,
    bodyColor: c.foreground,
    displayColor: c.foreground,
  );

  return base.copyWith(
    colorScheme: scheme,
    scaffoldBackgroundColor: c.background,
    canvasColor: c.background,
    dividerColor: c.border,
    splashFactory: NoSplash.splashFactory,
    highlightColor: c.accent,
    hoverColor: c.accent,
    textTheme: text.copyWith(
      bodyMedium: WkText.body(c),
      bodySmall: WkText.monoCaption(c),
      titleMedium: WkText.heading(c),
      titleSmall: WkText.heading(c),
      labelLarge: WkText.label(c),
      labelMedium: WkText.label(c),
      labelSmall: WkText.monoCaption(c),
    ),
    extensions: [c],
    appBarTheme: AppBarTheme(
      backgroundColor: c.card,
      foregroundColor: c.foreground,
      surfaceTintColor: const Color(0x00000000),
      elevation: 0,
      scrolledUnderElevation: 0,
      toolbarHeight: 44,
      centerTitle: false,
      titleTextStyle: WkText.heading(c),
      iconTheme: IconThemeData(color: c.foreground, size: 20),
      shape: Border(bottom: BorderSide(color: c.border, width: 1)),
    ),
    iconTheme: IconThemeData(color: c.foreground),
    tooltipTheme: TooltipThemeData(
      decoration: BoxDecoration(
        color: c.foreground,
        borderRadius: BorderRadius.zero,
      ),
      textStyle: WkText.monoCaption(c, color: c.background),
      padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
      waitDuration: const Duration(milliseconds: 400),
    ),
    popupMenuTheme: PopupMenuThemeData(
      color: c.popover,
      elevation: 0,
      surfaceTintColor: const Color(0x00000000),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.zero,
        side: BorderSide(color: c.cardRing, width: 1),
      ),
      textStyle: WkText.label(c, color: c.popoverForeground),
    ),
    dialogTheme: DialogThemeData(
      backgroundColor: c.popover,
      surfaceTintColor: const Color(0x00000000),
      elevation: 0,
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.zero,
        side: BorderSide(color: c.cardRing, width: 1),
      ),
      titleTextStyle: WkText.heading(c),
      contentTextStyle: WkText.body(c),
    ),
    snackBarTheme: SnackBarThemeData(
      backgroundColor: c.foreground,
      contentTextStyle: WkText.label(c, color: c.background),
      elevation: 0,
      behavior: SnackBarBehavior.floating,
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.zero),
    ),
    progressIndicatorTheme: ProgressIndicatorThemeData(
      color: c.primary,
      linearTrackColor: c.muted,
      circularTrackColor: c.muted,
    ),
    textSelectionTheme: TextSelectionThemeData(
      cursorColor: c.foreground,
      selectionColor: c.foreground.withValues(alpha: 0.20),
      selectionHandleColor: c.foreground,
    ),
    checkboxTheme: CheckboxThemeData(
      shape: const RoundedRectangleBorder(borderRadius: BorderRadius.zero),
      side: BorderSide(color: c.input, width: 1),
      fillColor: WidgetStateProperty.resolveWith(
        (states) => states.contains(WidgetState.selected)
            ? c.primary
            : Colors.transparent,
      ),
      checkColor: WidgetStatePropertyAll(c.primaryForeground),
    ),
    dividerTheme: DividerThemeData(color: c.border, thickness: 1, space: 1),
    pageTransitionsTheme: const PageTransitionsTheme(),
  );
}
