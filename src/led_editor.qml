// LED editor, run by led.rs with `qml6 led_editor.qml -- <mode> <#rrggbb> <percent> <seconds> <title> <hint> <de|en>`.
// Every change is logged as one line with the first four, so the tray can apply it live.
import QtQuick
import QtQuick.Controls
import QtQuick.Layouts
import QtQuick.Templates as T

ApplicationWindow {
    id: root

    readonly property var initial: Qt.application.arguments.slice(-7)
    readonly property color initialColor: initial[1]
    property string mode: initial[0]
    readonly property color chosen: Qt.hsva(hue.value, saturation.value, 1, 1)

    title: initial[4]
    visible: true
    width: 340
    height: minimumHeight
    minimumWidth: 280
    minimumHeight: content.implicitHeight + 32
    maximumHeight: minimumHeight

    function tr(de, en) {
        return initial[6] === "de" ? de : en;
    }
    function send() {
        console.log(mode, chosen.toString(), Math.round(brightness.value), speed.seconds);
    }
    function changed() {
        if (!throttle.running)
            throttle.start();
    }
    // Moving a color slider means wanting to see that color
    function colorMoved() {
        mode = "color";
        changed();
    }

    // The controller only follows about 10 times per second
    Timer {
        id: throttle
        interval: 50
        onTriggered: root.send()
    }
    onClosing: if (throttle.running) send()

    component Bar: T.Slider {
        id: bar
        property alias gradient: track.gradient
        property color knob: "white"
        Layout.fillWidth: true
        implicitHeight: 26
        opacity: enabled ? 1 : 0.4
        background: Rectangle {
            id: track
            y: 6
            width: bar.width
            height: 14
            radius: 7
            border.color: "#60808080"
        }
        handle: Rectangle {
            x: bar.visualPosition * (bar.width - width)
            y: 2
            width: 22
            height: 22
            radius: 11
            color: bar.knob
            border.width: bar.visualFocus || bar.pressed ? 4 : 3
            border.color: bar.visualFocus || bar.pressed ? root.palette.highlight : "white"
            Rectangle {
                anchors.fill: parent
                radius: 11
                color: "transparent"
                border.color: "#80000000"
            }
        }
    }

    ColumnLayout {
        id: content
        anchors { left: parent.left; right: parent.right; top: parent.top; margins: 16 }
        spacing: 6

        Repeater {
            model: [["status", root.tr("Statusanzeige (Standard)", "Status display (default)")], ["color", root.tr("Eigene Farbe", "Custom color")], ["rainbow", root.tr("Regenbogen", "Rainbow")]]
            RadioButton {
                required property var modelData
                text: modelData[1]
                checked: root.mode === modelData[0]
                onClicked: {
                    root.mode = modelData[0];
                    root.changed();
                }
            }
        }

        Label { text: hue.Accessible.name; Layout.topMargin: 8 }
        Bar {
            id: hue
            Accessible.name: root.tr("Farbton", "Hue")
            value: Math.max(0, root.initialColor.hsvHue)
            knob: Qt.hsva(value, 1, 1, 1)
            onMoved: root.colorMoved()
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0; color: "#ff0000" }
                GradientStop { position: 1 / 6; color: "#ffff00" }
                GradientStop { position: 2 / 6; color: "#00ff00" }
                GradientStop { position: 3 / 6; color: "#00ffff" }
                GradientStop { position: 4 / 6; color: "#0000ff" }
                GradientStop { position: 5 / 6; color: "#ff00ff" }
                GradientStop { position: 1; color: "#ff0000" }
            }
        }

        Label { text: saturation.Accessible.name }
        Bar {
            id: saturation
            Accessible.name: root.tr("Sättigung", "Saturation")
            value: root.initialColor.hsvSaturation
            knob: root.chosen
            onMoved: root.colorMoved()
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0; color: "white" }
                GradientStop { position: 1; color: Qt.hsva(hue.value, 1, 1, 1) }
            }
        }

        Label { text: root.tr("Helligkeit: ", "Brightness: ") + Math.round(brightness.value) + root.tr(" %", "%") }
        Bar {
            id: brightness
            Accessible.name: root.tr("Helligkeit", "Brightness")
            // The firmware's own display is not affected
            enabled: root.mode !== "status"
            from: 1
            to: 100
            stepSize: 1
            value: Number(root.initial[2])
            knob: Qt.hsva(0, 0, value / 100, 1)
            onMoved: root.changed()
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0; color: "black" }
                GradientStop { position: 1; color: root.mode === "rainbow" ? "white" : root.chosen }
            }
        }

        Label { text: root.tr("Regenbogen-Tempo: eine Runde in ", "Rainbow speed: one round in ") + speed.seconds + " s" }
        Bar {
            id: speed
            // Logarithmic, 60 s on the left to 3 s on the right
            readonly property int seconds: Math.round(60 * Math.pow(3 / 60, value))
            Accessible.name: root.tr("Regenbogen-Tempo", "Rainbow speed")
            enabled: root.mode === "rainbow"
            value: Math.log(Number(root.initial[3]) / 60) / Math.log(3 / 60)
            knob: root.palette.highlight
            onMoved: root.changed()
            gradient: Gradient {
                orientation: Gradient.Horizontal
                GradientStop { position: 0; color: root.palette.mid }
                GradientStop { position: 1; color: root.palette.mid }
            }
        }

        Label {
            text: root.initial[5]
            visible: text !== ""
            wrapMode: Text.Wrap
            opacity: 0.7
            Layout.fillWidth: true
            Layout.topMargin: 8
        }
    }
}
