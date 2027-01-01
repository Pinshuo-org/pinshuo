#pragma once

#include <QCursor>
#include <QEvent>
#include <QGuiApplication>
#include <QMouseEvent>
#include <QPointer>
#include <QTimer>
#include <QWindow>

// macOS: Qt's cocoa plugin drops mouse move, enter and leave while the application is not active (qnsview_mouse.mm), and the helper's panels never
// activate it, so nothing under a resting or moving pointer would light up until a button goes down. While inactive, read the pointer and send the
// moves ourselves to the non-activating window it is on, and a Leave when it goes. Presses and drags arrive from Qt as usual.
class HoverWhileInactive : public QObject {
public:
    explicit HoverWhileInactive(QObject *parent) : QObject(parent) {
        auto *timer = new QTimer(this);
        connect(timer, &QTimer::timeout, this, [this] { poll(); });
        timer->start(30);
    }

private:
    void poll() {
        if (QGuiApplication::applicationState() == Qt::ApplicationActive) {   // Qt reports the pointer itself
            m_window = nullptr;
            return;
        }
        if (QGuiApplication::mouseButtons() != Qt::NoButton) return;
        const QPoint at = QCursor::pos();
        QWindow *under = nullptr;
        const auto windows = QGuiApplication::topLevelWindows();
        for (QWindow *w : windows) {
            const Qt::WindowFlags f = w->flags();
            if (w->isExposed() && (f & Qt::WindowDoesNotAcceptFocus) && !(f & Qt::WindowTransparentForInput) && w->geometry().contains(at)) {
                under = w;
                if (w == m_window) break;     // Stay with the same one where two overlap
            }
        }
        if (m_window && m_window != under) {
            QEvent leave(QEvent::Leave);
            QCoreApplication::sendEvent(m_window, &leave);
        }
        // Only movement is reported: the QML tells a moving pointer from a resting one
        if (under && (under != m_window || at != m_at)) {
            const QPointF local = under->mapFromGlobal(QPointF(at));
            QMouseEvent move(QEvent::MouseMove, local, local, QPointF(at), Qt::NoButton, Qt::NoButton, QGuiApplication::keyboardModifiers());
            QCoreApplication::sendEvent(under, &move);
        }
        m_window = under;
        m_at = at;
    }
    QPointer<QWindow> m_window;
    QPoint m_at;
};
