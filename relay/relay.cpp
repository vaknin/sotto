// Lets Sotto paste into a window that isn't focused: it lends that window the keyboard for the few
// milliseconds a paste takes, without activating it, raising it or changing workspace.
//
//   sotto-relay paste <address> <xkb modifiers> <evdev key>
//   sotto-relay back
//
// This runs inside Hyprland, so it stays small and refuses whatever it isn't sure about; Sotto
// then falls back to switching windows.
#include <hyprland/src/desktop/state/FocusState.hpp>
#include <hyprland/src/desktop/state/WindowState.hpp>
#include <hyprland/src/desktop/view/WLSurface.hpp>
#include <hyprland/src/desktop/view/window/Window.hpp>
#include <hyprland/src/desktop/view/window/WindowBackend.hpp>
#include <hyprland/src/managers/SeatManager.hpp>
#include <hyprland/src/managers/SessionLockManager.hpp>
#include <hyprland/src/managers/eventLoop/EventLoopManager.hpp>
#include <hyprland/src/managers/eventLoop/EventLoopTimer.hpp>
#include <hyprland/src/plugins/PluginAPI.hpp>
#include <sstream>

// The keyboard comes back by itself after this, whatever happens to Sotto.
constexpr auto LONGEST = std::chrono::milliseconds(600);

static SP<CEventLoopTimer>         timer;
static WP<CWLSurfaceResource>      borrower;
static SP<IPC::Socket1::SCommand>  command;

static void back() {
    timer->updateTimeout(std::nullopt);
    // Only if the borrower still has it: the user may have changed windows meanwhile.
    if (borrower && g_pSeatManager->m_state.keyboardFocus.lock() == borrower.lock())
        g_pSeatManager->setKeyboardFocus(Desktop::focusState()->surface());
    borrower.reset();
}

static std::string paste(const std::string& address, uint32_t mods, uint32_t key) {
    if (borrower)
        return "busy";
    if (!g_pSeatManager->m_keyboard)
        return "no keyboard";
    if (g_pSessionLockManager->isSessionLocked())
        return "locked";
    for (auto const& w : Desktop::windowState()->windows()) {
        if (std::format("0x{:x}", reinterpret_cast<uintptr_t>(w.get())) != address)
            continue;
        if (!w->mapped() || w->backend().isX11() || !w->wlSurface() || !w->wlSurface()->resource())
            return "not possible for this window";
        const auto SURFACE = w->wlSurface()->resource();
        borrower           = SURFACE;
        timer->updateTimeout(LONGEST);
        g_pSeatManager->setKeyboardFocus(SURFACE);
        g_pSeatManager->sendKeyboardMods(mods, 0, 0, 0);
        g_pSeatManager->sendKeyboardKey(0, key, WL_KEYBOARD_KEY_STATE_PRESSED);
        g_pSeatManager->sendKeyboardKey(1, key, WL_KEYBOARD_KEY_STATE_RELEASED);
        g_pSeatManager->sendKeyboardMods(0, 0, 0, 0);
        return "ok";
    }
    return "no such window";
}

static IPC::Socket1::SResponse handle(const IPC::Socket1::SRequest& request) {
    std::istringstream in(request.command);
    std::string        name, what, address;
    uint32_t           mods = 0, key = 0;
    in >> name >> what;
    if (what == "back") {
        back();
        return "ok";
    }
    if (what == "paste" && in >> address >> mods >> key)
        return paste(address, mods, key);
    return "ready";
}

APICALL EXPORT std::string PLUGIN_API_VERSION() {
    return HYPRLAND_API_VERSION;
}

APICALL EXPORT PLUGIN_DESCRIPTION_INFO PLUGIN_INIT(HANDLE handle_) {
    if (std::string_view(__hyprland_api_get_hash()) != __hyprland_api_get_client_hash())
        throw std::runtime_error("built for another version of Hyprland");
    timer = makeShared<CEventLoopTimer>(std::nullopt, [](SP<CEventLoopTimer>, void*) { back(); }, nullptr);
    g_pEventLoopManager->addTimer(timer);
    command = HyprlandAPI::registerHyprCtlCommand(handle_, {.name = "sotto-relay", .match = IPC::Socket1::COMMAND_MATCH_PREFIX, .handler = handle});
    return {"sotto-relay", "Pastes dictations into windows that aren't focused", "Sotto", "1"};
}

APICALL EXPORT void PLUGIN_EXIT() {
    if (!timer)
        return;
    back();
    g_pEventLoopManager->removeTimer(timer);
    timer.reset();
    command.reset();
}
