(require "./testing/common.scm")

;; Targets stay outside /tmp, which OpenFileFloating maps to the plugin's own folder. The test's
;; HOME is below /tmp, so the variable case uses SHELL, which the test server sets to /bin/sh.
(define editor "printf 'EDITOR<%s>\\r\\n' \"$*\"\nIFS= read -r line\n")
(define (mouse type left alt line column)
  (test-session "mouse" (hash "event_type" type "left" left "right" #f "middle" #f "wheel_up" #f "wheel_down" #f
      "shift" #f "alt" alt "ctrl" #f "position" (hash "line" line "column" column))))
(define (terminals) (filter s-terminal? (s-panes)))
;; The only floating terminal while no editor is open.
(define (shell) (t-find (lambda (pane) (hash-ref pane "is_floating")) (terminals)))
(define (file-picker) (t-find (lambda (pane) (string-contains? (hash-ref pane "title") "Browse: ")) (s-panes)))
(define (content-line pane)
  (define lines (split-many (s-screen) "\n"))
  (define row (hash-ref pane "pane_content_y"))
  (define column (hash-ref pane "pane_content_x"))
  (define line (if (< row (length lines)) (list-ref lines row) ""))
  (if (< column (string-length line)) (substring line column (string-length line)) ""))

;; Print one path at the top of the shell, then hover it until link's tooltip shows. Hovering has
;; no effect of its own, so the highlight is known to be installed before the only click. The pane
;; keeps its tooltip until the pointer moves, so leave the previous path first.
(define (tooltip?) (string-contains? (s-screen) "Alt <Click> - Open"))
(define (show path)
  (s-text (string-append "printf '\\033[2J\\033[H%s\\n' '" path "'")) (s-key "Enter")
  (test-wait-for (string-append path " printed") (lambda ()
      (starts-with? (string-append (content-line (shell)) " ") (string-append path " ")))))
(define (click path)
  (show path)
  (define line (hash-ref (shell) "pane_content_y"))
  (define column (+ 1 (hash-ref (shell) "pane_content_x")))
  (test-wait-for "previous tooltip cleared" (lambda () (mouse "Motion" #f #f (+ line 4) column) (not (tooltip?))))
  (test-wait-for (string-append path " highlighted") (lambda () (mouse "Motion" #f #f line column) (tooltip?)))
  (mouse "Press" #t #t line column)
  (mouse "Release" #t #t line column))
(define (opens path arguments)
  (click path)
  (test-wait-for-text (string-append "EDITOR<" arguments ">"))
  (test-wait-for "one editor pane" (lambda () (= 3 (length (terminals)))))
  (s-key "Enter")
  (test-wait-for "editor closed" (lambda ()
      (and (= 2 (length (terminals))) (not (string-contains? (s-screen) "EDITOR<"))))))

(test "link opens clicked files and folders through real mouse routing" (hash "grants" '("RunCommands")) (lambda ()
    (s-fixture (hash) (hash "vi" editor))
    (s-start (hash "columns" 120 "rows" 36 "backgroundPlugins" '("yinz:link")))
    (test-wait-for-text "yinz-test>")
    ;; The tooltip needs a full frame, which floating panes have by default.
    (s-action "ToggleFloatingPanes")
    (test-wait-for "floating shell" (lambda ()
        (and (= 2 (length (terminals))) (shell) (string-contains? (content-line (shell)) "yinz-test>"))))
    (opens "/usr/bin/true" "/usr/bin/true")
    ;; The host passes no line number to plain vi, so this covers only removing the suffix.
    (opens "/usr/bin/env:12:3" "/usr/bin/env")
    (opens "/.$SHELL" "/./bin/sh")
    ;; Only a scan of the new folder highlights a bare relative name.
    (s-text "cd /usr") (s-key "Enter")
    (opens "bin/true" "/usr/bin/true")
    ;; link handles clicks in order, so the next editor shows that the missing path opened nothing.
    (click "/usr/link-test-missing")
    (opens "/bin/cat" "/bin/cat")
    (assert (not (file-picker)))
    (click "/usr")
    (test-wait-for "file picker" file-picker)
    (assert-equal (hash-ref (file-picker) "title") "Browse: /usr")
    (assert (= 2 (length (terminals))))))
