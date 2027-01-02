// AI-hint: Fixture: Qt Quick window with text fields for the on-screen keyboard tests.
import QtQuick
import QtQuick.Controls

ApplicationWindow {
    visible: true
    width: 360
    height: 200
    title: "mios-osk-qa-qt"
    Column {
        anchors.centerIn: parent
        spacing: 6
        TextField { id: field; focus: true; placeholderText: "editable" }
        TextField { echoMode: TextInput.Password }
        TextField { readOnly: true }
    }
}
