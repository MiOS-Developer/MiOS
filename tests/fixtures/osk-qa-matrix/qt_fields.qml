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
