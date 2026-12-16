"""Minimal synthetic notification daemon for the private D-Bus test session."""
from gi.repository import Gio, GLib

IFACE = "org.freedesktop.Notifications"
PATH = "/org/freedesktop/Notifications"
XML = """
<node><interface name="org.freedesktop.Notifications">
  <method name="GetCapabilities"><arg type="as" direction="out"/></method>
  <method name="GetServerInformation">
    <arg type="s" direction="out"/><arg type="s" direction="out"/>
    <arg type="s" direction="out"/><arg type="s" direction="out"/>
  </method>
  <method name="Notify">
    <arg type="s" direction="in"/><arg type="u" direction="in"/>
    <arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="s" direction="in"/><arg type="as" direction="in"/>
    <arg type="a{sv}" direction="in"/><arg type="i" direction="in"/>
    <arg type="u" direction="out"/>
  </method>
  <signal name="ActionInvoked"><arg type="u"/><arg type="s"/></signal>
  <signal name="NotificationClosed"><arg type="u"/><arg type="u"/></signal>
</interface></node>
"""
loop = GLib.MainLoop()
conn = Gio.bus_get_sync(Gio.BusType.SESSION, None)
spec = Gio.DBusNodeInfo.new_for_xml(XML)


def handle(bus, sender, path, interface, method, arguments, invocation):
    if method == "GetCapabilities":
        invocation.return_value(GLib.Variant("(as)", (["actions"],)))
    elif method == "GetServerInformation":
        invocation.return_value(GLib.Variant("(ssss)", ("Perch test", "synthetic", "1", "1.2")))
    elif method == "Notify":
        _, _, _, title, body, actions, _, _ = arguments.unpack()
        if title not in ("&lt;dummy&gt;", "close") or body != "synthetic" or "open" not in actions:
            invocation.return_dbus_error("org.freedesktop.Notifications.Error", "unexpected fixture")
            return
        notification_id = 1 if title == "&lt;dummy&gt;" else 2
        invocation.return_value(GLib.Variant("(u)", (notification_id,)))

        def response():
            if notification_id == 1:
                bus.emit_signal(
                    sender, PATH, IFACE, "ActionInvoked", GLib.Variant("(us)", (1, "open"))
                )
            else:
                bus.emit_signal(
                    sender, PATH, IFACE, "NotificationClosed", GLib.Variant("(uu)", (2, 1))
                )
            return False

        # The client subscribes after receiving the notification identifier.
        GLib.timeout_add(500, response)
    else:
        invocation.return_dbus_error("org.freedesktop.Notifications.Error", "unknown method")


register = getattr(conn, "register_object_with_closures2", conn.register_object)
register(PATH, spec.interfaces[0], handle, None, None)
owner = conn.call_sync(
    "org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "RequestName",
    GLib.Variant("(su)", (IFACE, 4)), None, Gio.DBusCallFlags.NONE, 2000, None,
)
if owner.unpack() != (1,):
    raise RuntimeError("private fixture did not acquire the notification service")
print("READY", flush=True)
loop.run()
