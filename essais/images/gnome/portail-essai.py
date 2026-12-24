# A portal's desktop side, for tests: agrees to everything, and has GNOME's
# compositor film. FENETRE=1: the focused window rather than the screen.
import os, sys
import dbus, dbus.service, dbus.mainloop.glib
from gi.repository import GLib

dbus.mainloop.glib.DBusGMainLoop(set_as_default=True)
bus = dbus.SessionBus()
NAME = 'org.freedesktop.impl.portal.desktop.essai'
IFACE = 'org.freedesktop.impl.portal.ScreenCast'
SESSION = 'org.freedesktop.impl.portal.Session'
CAST = 'org.gnome.Mutter.ScreenCast'
sessions = {}

class Session(dbus.service.Object):
    def __init__(self, path):
        super().__init__(bus, path)
        self.path, self.cursor, self.cast = path, 1, None
    @dbus.service.method(SESSION, in_signature='', out_signature='')
    def Close(self):
        print('session fermée par le portail', flush=True)
        self.end()
    @dbus.service.signal(SESSION, signature='')
    def Closed(self):
        pass
    def end(self):
        if self.cast:
            try: self.cast.Stop(dbus_interface=CAST + '.Session')
            except dbus.DBusException as e: print(e, flush=True)
            self.cast = None

class Portal(dbus.service.Object):
    @dbus.service.method(IFACE, in_signature='oosa{sv}', out_signature='ua{sv}')
    def CreateSession(self, handle, session, app, options):
        sessions[session] = Session(session)
        return 0, dbus.Dictionary({'session_id': 'essai'}, signature='sv')
    @dbus.service.method(IFACE, in_signature='oosa{sv}', out_signature='ua{sv}')
    def SelectSources(self, handle, session, app, options):
        print('choix :', dict(options), flush=True)
        sessions[session].cursor = int(options.get('cursor_mode', 1))
        return 0, dbus.Dictionary({}, signature='sv')
    @dbus.service.method(IFACE, in_signature='oossa{sv}', out_signature='ua{sv}', async_callbacks=('ok', 'ko'))
    def Start(self, handle, session, app, parent, options, ok, ko):
        if os.environ.get('REFUS'):
            return ok(1, dbus.Dictionary({}, signature='sv'))
        s = sessions[session]
        caster = dbus.Interface(bus.get_object(CAST, '/org/gnome/Mutter/ScreenCast'), CAST)
        s.cast = bus.get_object(CAST, caster.CreateSession(dbus.Dictionary({}, signature='sv')))
        cast = dbus.Interface(s.cast, CAST + '.Session')
        # The compositor counts from 0 where the portal has bits.
        props = dbus.Dictionary({'cursor-mode': dbus.UInt32({1: 0, 2: 1, 4: 2}[s.cursor])}, signature='sv')
        if os.environ.get('FENETRE'):
            stream = cast.RecordWindow(props)
        else:
            stream = cast.RecordMonitor('', props)
        stream = bus.get_object(CAST, stream)
        def added(node):
            print('noeud', node, flush=True)
            info = dbus.Dictionary({'size': dbus.Struct((1920, 1080), signature='ii')}, signature='sv')
            streams = dbus.Array([dbus.Struct((dbus.UInt32(node), info), signature='ua{sv}')], signature='(ua{sv})')
            ok(0, dbus.Dictionary({'streams': streams}, signature='sv'))
            if os.environ.get('ARRET'):
                def stop():
                    print('arrêt depuis le bureau', flush=True)
                    s.end(); s.Closed()
                GLib.timeout_add(int(os.environ['ARRET']), stop)
        stream.connect_to_signal('PipeWireStreamAdded', added, dbus_interface=CAST + '.Stream')
        cast.Start()
    @dbus.service.method('org.freedesktop.DBus.Properties', in_signature='ss', out_signature='v')
    def Get(self, iface, name):
        return self.GetAll(iface)[name]
    @dbus.service.method('org.freedesktop.DBus.Properties', in_signature='s', out_signature='a{sv}')
    def GetAll(self, iface):
        return {'AvailableSourceTypes': dbus.UInt32(3), 'AvailableCursorModes': dbus.UInt32(7), 'version': dbus.UInt32(5)}

name = dbus.service.BusName(NAME, bus)
portal = Portal(bus, '/org/freedesktop/portal/desktop')
print('prêt', flush=True)
GLib.MainLoop().run()
