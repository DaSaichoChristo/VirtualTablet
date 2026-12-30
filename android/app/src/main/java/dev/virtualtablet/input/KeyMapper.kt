package dev.virtualtablet.input

/**
 * Pure Android KeyEvent keycode -> Linux evdev keycode translation for M5
 * hardware keyboard capture. No Android framework types are referenced so the
 * mapping is testable on a plain JVM.
 */
data class KeyInputEvent(
    val keycode: Int,
    val phase: String,
    val modifiers: List<String>,
    val timestampUs: Long
)

object KeyMapper {
    /** Sentinel returned when an Android keycode has no safe evdev mapping. */
    const val EVDEV_NONE = -1

    const val PHASE_DOWN = "down"
    const val PHASE_UP = "up"
    const val PHASE_REPEAT = "repeat"

    // android.view.KeyEvent action constants (compile-time constants).
    const val ACTION_DOWN = 0
    const val ACTION_UP = 1
    const val ACTION_MULTIPLE = 2

    // Android KeyEvent keycode ranges.
    private const val ANDROID_KEYCODE_0 = 7
    private const val ANDROID_KEYCODE_A = 29
    private const val ANDROID_KEYCODE_F1 = 131
    private const val ANDROID_KEYCODE_NUMPAD_0 = 144

    // Linux evdev keycodes from <linux/input-event-codes.h>.
    private const val KEY_ESC = 1
    private const val KEY_1 = 2
    private const val KEY_2 = 3
    private const val KEY_3 = 4
    private const val KEY_4 = 5
    private const val KEY_5 = 6
    private const val KEY_6 = 7
    private const val KEY_7 = 8
    private const val KEY_8 = 9
    private const val KEY_9 = 10
    private const val KEY_0 = 11
    private const val KEY_MINUS = 12
    private const val KEY_EQUAL = 13
    private const val KEY_BACKSPACE = 14
    private const val KEY_TAB = 15
    private const val KEY_Q = 16
    private const val KEY_W = 17
    private const val KEY_E = 18
    private const val KEY_R = 19
    private const val KEY_T = 20
    private const val KEY_Y = 21
    private const val KEY_U = 22
    private const val KEY_I = 23
    private const val KEY_O = 24
    private const val KEY_P = 25
    private const val KEY_LEFTBRACE = 26
    private const val KEY_RIGHTBRACE = 27
    private const val KEY_ENTER = 28
    private const val KEY_LEFTCTRL = 29
    private const val KEY_A = 30
    private const val KEY_S = 31
    private const val KEY_D = 32
    private const val KEY_F = 33
    private const val KEY_G = 34
    private const val KEY_H = 35
    private const val KEY_J = 36
    private const val KEY_K = 37
    private const val KEY_L = 38
    private const val KEY_SEMICOLON = 39
    private const val KEY_APOSTROPHE = 40
    private const val KEY_GRAVE = 41
    private const val KEY_LEFTSHIFT = 42
    private const val KEY_BACKSLASH = 43
    private const val KEY_Z = 44
    private const val KEY_X = 45
    private const val KEY_C = 46
    private const val KEY_V = 47
    private const val KEY_B = 48
    private const val KEY_N = 49
    private const val KEY_M = 50
    private const val KEY_COMMA = 51
    private const val KEY_DOT = 52
    private const val KEY_SLASH = 53
    private const val KEY_RIGHTSHIFT = 54
    private const val KEY_KPASTERISK = 55
    private const val KEY_LEFTALT = 56
    private const val KEY_SPACE = 57
    private const val KEY_CAPSLOCK = 58
    private const val KEY_F1 = 59
    private const val KEY_F10 = 68
    private const val KEY_NUMLOCK = 69
    private const val KEY_SCROLLLOCK = 70
    private const val KEY_KP7 = 71
    private const val KEY_KP8 = 72
    private const val KEY_KP9 = 73
    private const val KEY_KPMINUS = 74
    private const val KEY_KP4 = 75
    private const val KEY_KP5 = 76
    private const val KEY_KP6 = 77
    private const val KEY_KPPLUS = 78
    private const val KEY_KP1 = 79
    private const val KEY_KP2 = 80
    private const val KEY_KP3 = 81
    private const val KEY_KP0 = 82
    private const val KEY_KPDOT = 83
    private const val KEY_F11 = 87
    private const val KEY_F12 = 88
    private const val KEY_KPENTER = 96
    private const val KEY_RIGHTCTRL = 97
    private const val KEY_KPSLASH = 98
    private const val KEY_SYSRQ = 99
    private const val KEY_RIGHTALT = 100
    private const val KEY_HOME = 102
    private const val KEY_UP = 103
    private const val KEY_PAGEUP = 104
    private const val KEY_LEFT = 105
    private const val KEY_RIGHT = 106
    private const val KEY_END = 107
    private const val KEY_DOWN = 108
    private const val KEY_PAGEDOWN = 109
    private const val KEY_INSERT = 110
    private const val KEY_DELETE = 111
    private const val KEY_MUTE = 113
    private const val KEY_KPEQUAL = 117
    private const val KEY_PAUSE = 119
    private const val KEY_KPCOMMA = 121
    private const val KEY_LEFTMETA = 125
    private const val KEY_RIGHTMETA = 126
    private const val KEY_EJECTCD = 161
    private const val KEY_NEXTSONG = 163
    private const val KEY_PLAYPAUSE = 164
    private const val KEY_PREVIOUSSONG = 165
    private const val KEY_STOPCD = 166
    private const val KEY_RECORD = 167
    private const val KEY_REWIND = 168
    private const val KEY_PAUSECD = 201
    private const val KEY_PLAY = 207
    private const val KEY_FASTFORWARD = 208
    private const val KEY_SEARCH = 217

    // Android letters A..Z (29..54) -> Linux KEY_A..KEY_Z in Android order.
    private val LETTER_EVDEV = intArrayOf(
        KEY_A, KEY_B, KEY_C, KEY_D, KEY_E, KEY_F, KEY_G, KEY_H, KEY_I, KEY_J,
        KEY_K, KEY_L, KEY_M, KEY_N, KEY_O, KEY_P, KEY_Q, KEY_R, KEY_S, KEY_T,
        KEY_U, KEY_V, KEY_W, KEY_X, KEY_Y, KEY_Z
    )

    // Android 0..9 (7..16) -> Linux KEY_0..KEY_9 in Android order.
    private val DIGIT_EVDEV = intArrayOf(
        KEY_0, KEY_1, KEY_2, KEY_3, KEY_4, KEY_5, KEY_6, KEY_7, KEY_8, KEY_9
    )

    // Android F1..F12 (131..142) -> Linux KEY_F1..KEY_F12 in Android order.
    private val FUNCTION_EVDEV = intArrayOf(
        KEY_F1, 60, 61, 62, 63, 64, 65, 66, 67, KEY_F10, KEY_F11, KEY_F12
    )

    // Android NUMPAD_0..9 (144..153) -> Linux KEY_KP0..KEY_KP9 in Android order.
    private val NUMPAD_EVDEV = intArrayOf(
        KEY_KP0, KEY_KP1, KEY_KP2, KEY_KP3, KEY_KP4, KEY_KP5, KEY_KP6, KEY_KP7, KEY_KP8, KEY_KP9
    )

    private val EXPLICIT_EVDEV: Map<Int, Int> = mapOf(
        19 to KEY_UP,            // DPAD_UP
        20 to KEY_DOWN,          // DPAD_DOWN
        21 to KEY_LEFT,          // DPAD_LEFT
        22 to KEY_RIGHT,         // DPAD_RIGHT
        55 to KEY_COMMA,         // COMMA
        56 to KEY_DOT,           // PERIOD
        57 to KEY_LEFTALT,       // ALT_LEFT
        58 to KEY_RIGHTALT,      // ALT_RIGHT
        59 to KEY_LEFTSHIFT,     // SHIFT_LEFT
        60 to KEY_RIGHTSHIFT,    // SHIFT_RIGHT
        61 to KEY_TAB,           // TAB
        62 to KEY_SPACE,         // SPACE
        66 to KEY_ENTER,         // ENTER
        23 to KEY_ENTER,         // DPAD_CENTER (shares ENTER; ENTER is canonical reverse)
        67 to KEY_BACKSPACE,     // DEL
        68 to KEY_GRAVE,         // GRAVE
        69 to KEY_MINUS,         // MINUS
        70 to KEY_EQUAL,         // EQUALS
        71 to KEY_LEFTBRACE,     // LEFT_BRACKET
        72 to KEY_RIGHTBRACE,    // RIGHT_BRACKET
        73 to KEY_BACKSLASH,     // BACKSLASH
        74 to KEY_SEMICOLON,     // SEMICOLON
        75 to KEY_APOSTROPHE,    // APOSTROPHE
        76 to KEY_SLASH,         // SLASH
        84 to KEY_SEARCH,        // SEARCH
        85 to KEY_PLAYPAUSE,     // MEDIA_PLAY_PAUSE
        86 to KEY_STOPCD,        // MEDIA_STOP
        87 to KEY_NEXTSONG,      // MEDIA_NEXT
        88 to KEY_PREVIOUSSONG,  // MEDIA_PREVIOUS
        89 to KEY_REWIND,        // MEDIA_REWIND
        90 to KEY_FASTFORWARD,   // MEDIA_FAST_FORWARD
        91 to KEY_MUTE,          // MUTE
        92 to KEY_PAGEUP,        // PAGE_UP
        93 to KEY_PAGEDOWN,      // PAGE_DOWN
        111 to KEY_ESC,          // ESCAPE
        112 to KEY_DELETE,       // FORWARD_DEL
        113 to KEY_LEFTCTRL,     // CTRL_LEFT
        114 to KEY_RIGHTCTRL,    // CTRL_RIGHT
        115 to KEY_CAPSLOCK,     // CAPS_LOCK
        116 to KEY_SCROLLLOCK,   // SCROLL_LOCK
        117 to KEY_LEFTMETA,     // META_LEFT
        118 to KEY_RIGHTMETA,    // META_RIGHT
        120 to KEY_SYSRQ,        // SYSRQ
        121 to KEY_PAUSE,        // BREAK
        122 to KEY_HOME,         // MOVE_HOME
        123 to KEY_END,          // MOVE_END
        124 to KEY_INSERT,       // INSERT
        126 to KEY_PLAY,         // MEDIA_PLAY
        127 to KEY_PAUSECD,      // MEDIA_PAUSE
        129 to KEY_EJECTCD,      // MEDIA_EJECT
        130 to KEY_RECORD,       // MEDIA_RECORD
        143 to KEY_NUMLOCK,      // NUM_LOCK
        154 to KEY_KPSLASH,      // NUMPAD_DIVIDE
        155 to KEY_KPASTERISK,   // NUMPAD_MULTIPLY
        156 to KEY_KPMINUS,      // NUMPAD_SUBTRACT
        157 to KEY_KPPLUS,       // NUMPAD_ADD
        158 to KEY_KPDOT,        // NUMPAD_DOT
        159 to KEY_KPCOMMA,      // NUMPAD_COMMA
        160 to KEY_KPENTER,      // NUMPAD_ENTER
        161 to KEY_KPEQUAL       // NUMPAD_EQUALS
    )

    private val ANDROID_TO_EVDEV: Map<Int, Int> = buildMap {
        for (i in LETTER_EVDEV.indices) put(ANDROID_KEYCODE_A + i, LETTER_EVDEV[i])
        for (i in DIGIT_EVDEV.indices) put(ANDROID_KEYCODE_0 + i, DIGIT_EVDEV[i])
        for (i in FUNCTION_EVDEV.indices) put(ANDROID_KEYCODE_F1 + i, FUNCTION_EVDEV[i])
        for (i in NUMPAD_EVDEV.indices) put(ANDROID_KEYCODE_NUMPAD_0 + i, NUMPAD_EVDEV[i])
        putAll(EXPLICIT_EVDEV)
    }

    // First Android keycode wins for shared evdev codes (e.g. ENTER/DPAD_CENTER).
    private val EVDEV_TO_ANDROID: Map<Int, Int> = buildMap {
        for ((androidCode, evdevCode) in ANDROID_TO_EVDEV) {
            if (!containsKey(evdevCode)) put(evdevCode, androidCode)
        }
    }

    /**
     * Map an Android KeyEvent keycode to a Linux evdev keycode.
     * Returns [EVDEV_NONE] (-1) for unmapped/system keycodes; callers must skip
     * those events and never send an invalid evdev code to the host.
     */
    fun mapKeyCode(androidKeyCode: Int): Int =
        ANDROID_TO_EVDEV[androidKeyCode] ?: EVDEV_NONE

    /** Reverse lookup used by tests and diagnostics; -1 when unmapped. */
    fun androidKeyCodeFor(evdevKeycode: Int): Int =
        EVDEV_TO_ANDROID[evdevKeycode] ?: EVDEV_NONE

    /** Map an Android KeyEvent action (and repeat count) to a protocol phase. */
    fun phaseForAction(action: Int, repeatCount: Int): String? = when (action) {
        ACTION_DOWN -> if (repeatCount > 0) PHASE_REPEAT else PHASE_DOWN
        ACTION_UP -> PHASE_UP
        ACTION_MULTIPLE -> PHASE_REPEAT
        else -> null
    }

    /** Map Android KeyEvent.getMetaState() to protocol modifier names. */
    fun modifiersFromMetaState(metaState: Int): List<String> =
        InputMapper.modifiersFromMetaState(metaState)
}
