(require "./testing/common.scm")
;; Wait for a layout's list row before typing. Its bare name can match a toast or pane title while
;; the list is still opening, when the palette ignores typed text.
(define (open-layout-actions)
  (s-key "Ctrl Alt p") (s-text "Layouts") (test-wait-for-text "› Layouts…") (s-key "Enter")
  (test-wait-for-text "palette-layout — Custom") (s-text "palette-layout") (test-wait-for-text "› palette-layout") (s-key "Enter")
  (test-wait-for-text "Open layout in new tabs"))
(test "layout palette saves edits applies and deletes a layout in a real session"
  (hash "grants" '("OpenFiles" "RunCommands" "OpenTerminalsOrPlugins")) (lambda ()
    (define home (s-fixture (hash) (hash "vi"
          "printf 'LAYOUT EDITOR: %s\\r\\n' \"$1\"\nwhile IFS= read -r line; do printf 'EDITOR INPUT: %s\\r\\n' \"$line\"; done\n")))
    (s-start (hash "columns" 160 "rows" 40
        "backgroundPlugins" (list (hash "path" "yinz:layout-palette" "configuration" (hash "shared" "true")))))
    (test-wait-for-text "yinz-test>")
    (s-key "Ctrl Alt p") (s-text "Save session as layout") (test-wait-for-text "› Save session as layout…") (s-key "Enter")
    (test-wait-for-text "Name (optional):") (s-text "palette-layout") (s-key "Enter") (s-key "Enter") (s-key "Enter")
    (test-wait-for-text "Layout saved")
    (open-layout-actions) (s-text "Edit layout") (test-wait-for-text "› Edit layout in editor") (s-key "Enter")
    (test-wait-for-text "LAYOUT EDITOR:")
    ;; The path is read from the pane's title: the completion toast can cover it on screen.
    (define layout-path
      (string-append (substring home 0 (- (string-length home) 5)) "/config/layouts/palette-layout.kdl"))
    (test-wait-for "focused tiled editor" (lambda ()
        (t-find (lambda (pane) (and (s-terminal? pane) (hash-ref pane "is_focused")
              (string-contains? (hash-ref pane "title") layout-path)
              (not (hash-ref pane "is_floating")) (not (hash-ref pane "is_suppressed")))) (s-panes))))
    ;; The palette closes as the action completes, which can trail the editor opening. Until it
    ;; has, typed text goes to the palette and Ctrl Alt p closes it rather than opening it.
    (test-wait-for-text "Layout editor opened")
    (s-text "still-visible") (s-key "Enter") (test-wait-for-text "EDITOR INPUT: still-visible")
    (s-action "CloseFocus;")
    (test-wait-for "editor closes and original terminal remains" (lambda ()
        (and (= 1 (length (filter s-terminal? (s-panes)))) (not (string-contains? (s-screen) "LAYOUT EDITOR:")))))
    (s-action "NewPane;") (test-wait-for "two terminal panes" (lambda () (= 2 (length (filter s-terminal? (s-panes))))))
    (open-layout-actions) (s-text "Apply layout") (test-wait-for-text "› Apply layout…") (s-key "Enter") (test-wait-for-text "Retain existing panes:")
    (s-key "Enter") (s-key "Enter") (s-key "Down") (s-key "Enter")
    (test-wait-for "saved layout restores one terminal pane" (lambda () (= 1 (length (filter s-terminal? (s-panes))))))
    ;; The layout lands before the plugin's reply closes the palette; a Ctrl Alt p before that
    ;; would close it instead of opening a new one.
    (test-wait-for-text "Layout application requested")
    (open-layout-actions) (s-text "Delete layout") (test-wait-for-text "› Delete layout…") (s-key "Enter") (test-wait-for-text "Permanently removes this saved layout file")
    (s-key "Down") (s-key "Enter") (test-wait-for-text "Layout deleted")))
(define (open-import)
  (s-key "Ctrl Alt p") (s-text "Import layout") (test-wait-for-text "› Import layout…") (s-key "Enter")
  (test-wait-for-text "Layout KDL:"))
(define (import-layout name source)
  (open-import) (s-text name) (s-key "Enter") (s-text source) (s-key "Enter") (s-key "Enter"))
(test "layout palette imports valid layouts once and keeps a layout whose deletion is cancelled"
  (hash "grants" '("RunCommands")) (lambda ()
    (s-start (hash "columns" 160 "rows" 40
        "backgroundPlugins" (list (hash "path" "yinz:layout-palette" "configuration" (hash "shared" "true")))))
    (test-wait-for-text "yinz-test>")
    ;; The host's message names only the source. The rendered diagnostic adds its line number.
    (import-layout "imported" "layout { pane size=oops; }")
    (test-wait-for-text "Invalid layout") (test-wait-for-text "parse_layout_api:1:")
    (s-key "Ctrl Alt p") (test-wait-for "palette closes" (lambda () (not (string-contains? (s-screen) "Invalid layout"))))
    (import-layout "imported" "layout { pane; }")
    (test-wait-for-text "Save imported layout") (s-key "Enter") (s-key "Enter")
    (test-wait-for-text "Layout saved")
    (import-layout "imported" "layout { pane; }")
    (test-wait-for-text "Save imported layout") (s-key "Enter") (s-key "Enter")
    (test-wait-for-text "already exists")
    (s-key "Ctrl Alt p") (test-wait-for "palette closes" (lambda () (not (string-contains? (s-screen) "Save imported layout"))))
    (s-key "Ctrl Alt p") (s-text "Layouts") (test-wait-for-text "› Layouts…") (s-key "Enter")
    (test-wait-for-text "imported — Custom") (s-text "imported") (test-wait-for-text "› imported") (s-key "Enter")
    (test-wait-for-text "Open layout in new tabs")
    (s-text "Delete layout") (test-wait-for-text "› Delete layout…") (s-key "Enter")
    (test-wait-for-text "Permanently removes this saved layout file")
    ;; Cancel has the initial focus and returns to the layout's actions.
    (s-key "Enter")
    (test-wait-for "deletion is cancelled" (lambda ()
        (not (string-contains? (s-screen) "Permanently removes this saved layout file"))))
    (s-key "Ctrl Alt p") (test-wait-for "palette closes" (lambda () (not (string-contains? (s-screen) "Delete layout"))))
    (s-key "Ctrl Alt p") (s-text "Layouts") (test-wait-for-text "› Layouts…") (s-key "Enter")
    (test-wait-for-text "imported — Custom") (s-text "imported") (test-wait-for-text "› imported") (s-key "Enter")
    (test-wait-for-text "Open layout in new tabs")))
