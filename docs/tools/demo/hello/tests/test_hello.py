from hello import main


def test_main(capsys):
    main()
    assert capsys.readouterr().out == "Hello from hello!\n"
